//! GPT partitions as the kernel numbers them, the PS5 M.2 SSD's (LBA 65537)
//! too, which libblkid does not see.
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

pub const ROOT_X86_64: &str = "4f68bce3-e8cd-4db1-96e7-fbcaf984b709";
pub const LINUX_DATA: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";

pub struct Part {
    pub dev: PathBuf,
    pub name: String,
    pub uuid: String,
    pub kind: String,
}

fn guid(b: &[u8]) -> String {
    let h = |r: &[u8]| r.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let le = |r: &[u8]| h(&r.iter().rev().copied().collect::<Vec<_>>());
    format!(
        "{}-{}-{}-{}-{}",
        le(&b[0..4]),
        le(&b[4..6]),
        le(&b[6..8]),
        h(&b[8..10]),
        h(&b[10..16])
    )
}

fn u(b: &[u8], at: usize, n: usize) -> u64 {
    b[at..at + n]
        .iter()
        .rev()
        .fold(0, |v, &x| v << 8 | x as u64)
}

/// (number, type, PARTUUID, name) of each used entry, from the first header found.
pub fn table(disk: &Path, sector: u64) -> Vec<(u32, String, String, String)> {
    let Ok(f) = File::open(disk) else {
        return vec![];
    };
    for lba in [1, 65537] {
        let mut h = vec![0; 92];
        if f.read_exact_at(&mut h, lba * sector).is_err() || &h[..8] != b"EFI PART" {
            continue;
        }
        let (at, n, size) = (u(&h, 72, 8), u(&h, 80, 4).min(256), u(&h, 84, 4) as usize);
        if size < 128 {
            continue;
        }
        let mut e = vec![0; n as usize * size];
        if f.read_exact_at(&mut e, at * sector).is_err() {
            continue;
        }
        return e
            .chunks(size)
            .enumerate()
            .filter(|(_, e)| e[..16].iter().any(|&b| b != 0))
            .map(|(i, e)| {
                let name: Vec<u16> = e[56..128]
                    .chunks(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|&c| c != 0)
                    .collect();
                (
                    i as u32 + 1,
                    guid(&e[..16]),
                    guid(&e[16..32]),
                    String::from_utf16_lossy(&name),
                )
            })
            .collect();
    }
    vec![]
}

/// Every disk's partitions; USB drives before the SSD.
pub fn partitions() -> Vec<Part> {
    let sys = Path::new("/sys/class/block");
    let read = |p: PathBuf| {
        fs::read_to_string(p)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let mut disks: Vec<String> = fs::read_dir(sys)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.path().join("partition").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    disks.sort_by_key(|d| (d.starts_with("nvme"), d.clone()));
    let mut parts = vec![];
    for d in disks {
        let sector = read(sys.join(&d).join("queue/logical_block_size"))
            .parse()
            .unwrap_or(512);
        let children: Vec<(String, String)> = fs::read_dir(sys.join(&d))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|c| c.path().join("partition").exists())
            .map(|c| {
                (
                    read(c.path().join("partition")),
                    c.file_name().to_string_lossy().into_owned(),
                )
            })
            .collect();
        for (n, kind, uuid, name) in table(&Path::new("/dev").join(&d), sector) {
            if let Some((_, c)) = children.iter().find(|(p, _)| *p == n.to_string()) {
                parts.push(Part {
                    dev: Path::new("/dev").join(c),
                    name,
                    uuid,
                    kind,
                });
            }
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn reads_sfdisk() {
        let img = std::env::temp_dir().join(format!("ps5boot-gpt-{}.img", std::process::id()));
        File::create(&img).unwrap().set_len(8 << 20).unwrap();
        let mut c = Command::new("sfdisk")
            .args(["--quiet"])
            .arg(&img)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let script = "label: gpt\nstart=2048, size=4096, type=4f68bce3-e8cd-4db1-96e7-fbcaf984b709, name=ps5root, uuid=01234567-89ab-cdef-0123-456789abcdef\nstart=6144, size=2048, type=uefi, name=ps5boot\n";
        c.stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        assert!(c.wait().unwrap().success());
        let t = table(&img, 512);
        let _ = fs::remove_file(&img);
        assert_eq!(t.len(), 2);
        assert_eq!(
            t[0],
            (
                1,
                ROOT_X86_64.into(),
                "01234567-89ab-cdef-0123-456789abcdef".into(),
                "ps5root".into()
            )
        );
        assert_eq!(
            (t[1].0, t[1].1.as_str(), t[1].3.as_str()),
            (2, "c12a7328-f81f-11d2-ba4b-00a0c93ec93b", "ps5boot")
        );
    }
}
