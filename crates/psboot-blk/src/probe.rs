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

/// ext4, btrfs, xfs or vfat from the first [`PROBE`] bytes.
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
    File::open(dev).ok()?.read_exact_at(&mut b, 0).ok()?;
    fs_in(&b)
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
        ] {
            let f = dir.join(kind);
            assert!(Command::new(mkfs[0]).args(&mkfs[1..]).arg(&f).arg(size).status().unwrap().success());
            let fs = probe(&f).unwrap();
            assert_eq!((fs.kind, fs.label.as_str(), fs.uuid.as_str()), (kind, label, uuid));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
