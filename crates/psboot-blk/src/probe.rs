//! Which file system a device holds, from its superblock.
use crate::gpt::le;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

pub struct Fs {
    pub kind: &'static str,
    pub label: String,
    pub uuid: String,
}

/// How many bytes [`fs_in`] looks at.
pub const PROBE: usize = 0x11000;

fn uuid(b: &[u8]) -> String {
    let h = |r: &[u8]| r.iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!("{}-{}-{}-{}-{}", h(&b[0..4]), h(&b[4..6]), h(&b[6..8]), h(&b[8..10]), h(&b[10..16]))
}

/// ext4, btrfs, xfs, vfat, exfat, ntfs or iso9660 from the first [`PROBE`] bytes; exfat's and ntfs' labels are
/// elsewhere.
pub fn fs_in(b: &[u8]) -> Option<Fs> {
    let text =
        |r: &[u8]| String::from_utf8_lossy(r.split(|&c| c == 0).next().unwrap_or_default()).trim_end().to_string();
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
    if &b[3..11] == b"EXFAT   " {
        let id = le(b, 0x64, 4);
        return Some(Fs { kind: "exfat", label: String::new(), uuid: format!("{:04X}-{:04X}", id >> 16, id & 0xffff) });
    }
    if &b[3..11] == b"NTFS    " {
        return Some(Fs { kind: "ntfs", label: String::new(), uuid: format!("{:016X}", le(b, 0x48, 8)) });
    }
    if &b[0x8000..0x8006] == b"\x01CD001" {
        let d = &b[0x832d..0x833d];
        let t = |r: core::ops::Range<usize>| String::from_utf8_lossy(&d[r]).into_owned();
        let uuid =
            format!("{}-{}-{}-{}-{}-{}-{}", t(0..4), t(4..6), t(6..8), t(8..10), t(10..12), t(12..14), t(14..16));
        return Some(Fs { kind: "iso9660", label: text(&b[0x8028..0x8048]), uuid });
    }
    if b[0x1fe..0x200] == [0x55, 0xaa] {
        let at = if &b[0x52..0x57] == b"FAT32" {
            0x43
        } else if &b[0x36..0x39] == b"FAT" {
            0x27
        } else {
            return None;
        };
        let id = le(b, at, 4);
        let label = text(&b[at + 4..at + 15]);
        let label = if label == "NO NAME" { String::new() } else { label };
        return Some(Fs { kind: "vfat", label, uuid: format!("{:04X}-{:04X}", id >> 16, id & 0xffff) });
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

/// The volume label entry in the root directory's first cluster.
fn exfat_label(f: &File, b: &[u8]) -> Option<String> {
    let (sector, cluster) = (b[0x6c] as u32, b[0x6d] as u32);
    let at = (le(b, 0x58, 4) + ((le(b, 0x60, 4)).checked_sub(2)? << cluster)) << sector;
    let mut dir = vec![0; (1usize << (sector + cluster)).min(1 << 16)];
    f.read_exact_at(&mut dir, at).ok()?;
    let e = dir.chunks_exact(32).take_while(|e| e[0] != 0).find(|e| e[0] == 0x83)?;
    let n = (e[1] as usize).min(11);
    let u: Vec<u16> = e[2..2 + 2 * n].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(String::from_utf16_lossy(&u))
}

/// The volume name attribute of $Volume, the MFT's fourth record.
fn ntfs_label(f: &File, b: &[u8]) -> Option<String> {
    let cluster = le(b, 0xb, 2) * le(b, 0xd, 1);
    let size = match b[0x40] as i8 {
        n if n < 0 => 1u64 << -n,
        n => n as u64 * cluster,
    };
    let mut r = vec![0; size.min(1 << 16) as usize];
    f.read_exact_at(&mut r, le(b, 0x30, 8) * cluster + 3 * size).ok()?;
    if &r[..4] != b"FILE" {
        return None;
    }
    let mut at = le(&r, 0x14, 2) as usize;
    while at + 0x18 <= r.len() {
        let (kind, len) = (le(&r, at, 4), le(&r, at + 4, 4) as usize);
        if kind == 0xffff_ffff || len == 0 {
            return None;
        }
        if kind == 0x60 {
            let (n, from) = (le(&r, at + 0x10, 4) as usize, at + le(&r, at + 0x14, 2) as usize);
            let u: Vec<u16> =
                r.get(from..from + n)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            return Some(String::from_utf16_lossy(&u));
        }
        at += len;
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
}
