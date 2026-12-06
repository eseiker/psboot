//! Finding a root: file systems by LABEL= and UUID=, GPT partitions by
//! PARTLABEL= and PARTUUID=, MBR ones by PARTUUID= as Linux makes theirs up,
//! then by partition type, on the disks a [`Disks`] names.
use crate::gpt::{self, ESP, Entry, LINUX_DATA, ROOT, XBOOTLDR};
use crate::probe::{Fs, probe};
use std::fs;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// Where BLS entries may be: /boot on its own first, then a root.
pub const TYPES: [&str; 4] = [XBOOTLDR, ESP, ROOT, LINUX_DATA];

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
            for entry in gpt::table(&disk, sector) {
                if let Some(dev) = self.partition(&disk, entry.n) {
                    v.push(Part { dev, entry });
                }
            }
        }
        v
    }

    /// The partition of an MBR disk that Linux gives the PARTUUID `id`: the
    /// disk's signature and the partition's number, `xxxxxxxx-nn` in hex. No
    /// disk without a signature, none with a GPT.
    fn mbr(&self, id: &str) -> Option<PathBuf> {
        let (sig, n) = id.split_once('-').filter(|(s, n)| s.len() == 8 && n.len() == 2)?;
        let (sig, n) = (u32::from_str_radix(sig, 16).ok().filter(|&s| s != 0)?, u32::from_str_radix(n, 16).ok()?);
        let has = |(disk, sector): &(PathBuf, u64)| {
            let mut b = vec![0; *sector as usize];
            let read = fs::File::open(disk).is_ok_and(|f| f.read_exact_at(&mut b, 0).is_ok());
            // Its signature, the four partitions' types (ee: a GPT's), 55 aa.
            read && b[440..444] == sig.to_le_bytes()
                && (0..4).all(|i| b[450 + 16 * i] != 0xee)
                && b[510..512] == [0x55, 0xaa]
        };
        self.disks().iter().find(|d| has(d)).and_then(|(disk, _)| self.partition(disk, n))
    }

    /// LABEL= and UUID= name file systems, PARTLABEL= and PARTUUID= GPT
    /// partitions with one on them, PARTUUID= an MBR one too ([`Disks::mbr`]),
    /// anything else a block device node. LABEL= and PARTLABEL= stand in for each other
    /// where `boots` says yes.
    fn find(&self, spec: &str, boots: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
        let by_fs = |f: &dyn Fn(&Fs) -> bool| self.devices().into_iter().find(|d| probe(d).is_some_and(|fs| f(&fs)));
        let by_part = |f: &dyn Fn(&Entry) -> bool| {
            self.partitions().into_iter().find(|p| f(&p.entry) && probe(&p.dev).is_some()).map(|p| p.dev)
        };
        match spec.split_once('=') {
            Some(("LABEL", v)) => by_fs(&|f| f.label == v).or_else(|| by_part(&|e| e.name == v).filter(|d| boots(d))),
            Some(("UUID", v)) => by_fs(&|f| f.uuid.eq_ignore_ascii_case(v)),
            Some(("PARTLABEL", v)) => {
                by_part(&|e| e.name == v).or_else(|| by_fs(&|f| f.label == v).filter(|d| boots(d)))
            }
            Some(("PARTUUID", v)) => {
                by_part(&|e| e.uuid.eq_ignore_ascii_case(v)).or_else(|| self.mbr(v).filter(|d| probe(d).is_some()))
            }
            _ => Some(PathBuf::from(spec)).filter(|d| is_block(d)),
        }
    }

    /// The XBOOTLDR, else the ESP, that boots on the disk with dev on it:
    /// where the Boot Loader Specification puts the entries of the root on dev.
    fn colocated(&self, dev: &Path, boots: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
        self.disks().into_iter().find_map(|(disk, sector)| {
            let parts: Vec<(PathBuf, Entry)> =
                gpt::table(&disk, sector).into_iter().filter_map(|e| Some((self.partition(&disk, e.n)?, e))).collect();
            if !parts.iter().any(|(d, _)| d == dev) {
                return None;
            }
            [XBOOTLDR, ESP]
                .iter()
                .find_map(|t| parts.iter().filter(|(_, e)| e.kind == *t).map(|(d, _)| d.clone()).find(|d| boots(d)))
        })
    }

    /// The first partition of [`TYPES`], in that order, that boots.
    fn by_type(&self, boots: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
        let parts = self.partitions();
        TYPES.iter().find_map(|t| {
            parts
                .iter()
                .filter(|p| p.entry.kind == *t && probe(&p.dev).is_some())
                .map(|p| p.dev.clone())
                .find(|d| boots(d))
        })
    }
}

/// Whether `p` is a block device: a node named on a command line may be any file.
pub fn is_block(p: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    fs::metadata(p).is_ok_and(|m| m.file_type().is_block_device())
}

/// Linux: /sys/class/block and /dev. NVMe last.
pub struct Sysfs;

/// /sys/class/block, or PSBOOT_SYS for tests: never when the kernel is locked down, or does not say it is not.
fn sys() -> PathBuf {
    let open = || fs::read_to_string("/sys/kernel/security/lockdown").is_ok_and(|s| s.contains("[none]"));
    match std::env::var_os("PSBOOT_SYS") {
        Some(p) if open() => p.into(),
        _ => "/sys/class/block".into(),
    }
}

fn ordered(mut v: Vec<String>) -> Vec<String> {
    v.sort_by(|a, b| (a.starts_with("nvme"), a).cmp(&(b.starts_with("nvme"), b)));
    v
}

impl Disks for Sysfs {
    fn disks(&self) -> Vec<(PathBuf, u64)> {
        let names =
            fs::read_dir(sys()).into_iter().flatten().flatten().filter(|e| !e.path().join("partition").exists());
        let names = ordered(names.map(|e| e.file_name().to_string_lossy().into_owned()).collect());
        names
            .into_iter()
            .map(|d| {
                let sector = fs::read_to_string(sys().join(&d).join("queue/logical_block_size"))
                    .ok()
                    .and_then(|s| s.trim().parse().ok());
                (Path::new("/dev").join(d), sector.unwrap_or(512))
            })
            .collect()
    }

    fn partition(&self, disk: &Path, n: u32) -> Option<PathBuf> {
        let (dir, n) = (sys().join(disk.file_name()?), n.to_string());
        fs::read_dir(dir)
            .ok()?
            .flatten()
            .find(|c| fs::read_to_string(c.path().join("partition")).is_ok_and(|p| p.trim() == n))
            .map(|c| Path::new("/dev").join(c.file_name()))
    }

    fn devices(&self) -> Vec<PathBuf> {
        let names =
            fs::read_dir(sys()).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        ordered(names.collect()).into_iter().map(|d| Path::new("/dev").join(d)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    struct Image(PathBuf);

    impl Disks for Image {
        fn disks(&self) -> Vec<(PathBuf, u64)> {
            vec![(self.0.clone(), 512)]
        }
        fn partition(&self, _: &Path, n: u32) -> Option<PathBuf> {
            Some(PathBuf::from(format!("/fake/p{n}")))
        }
        fn devices(&self) -> Vec<PathBuf> {
            vec![]
        }
    }

    #[test]
    fn nvme_last() {
        let v = ordered(["nvme0n1", "sda", "loop1", "nvme0n1p1", "mmcblk0"].map(String::from).to_vec());
        assert_eq!(v, ["loop1", "mmcblk0", "sda", "nvme0n1", "nvme0n1p1"]);
    }

    #[test]
    fn colocated() {
        let img = std::env::temp_dir().join(format!("psboot-colocated-{}", std::process::id()));
        fs::File::create(&img).unwrap().set_len(64 << 20).unwrap();
        let mut c = Command::new("sfdisk").arg("--quiet").arg(&img).stdin(Stdio::piped()).spawn().unwrap();
        let table = format!("label: gpt\nsize=8MiB, type={ROOT}\nsize=8MiB, type={ESP}\nsize=8MiB, type={ESP}\n");
        c.stdin.take().unwrap().write_all(table.as_bytes()).unwrap();
        assert!(c.wait().unwrap().success());
        let d = Image(img.clone());
        let p = |n: u32| PathBuf::from(format!("/fake/p{n}"));
        assert_eq!(d.colocated(&p(1), &|_| true), Some(p(2)));
        assert_eq!(d.colocated(&p(1), &|x| x == p(3)), Some(p(3)));
        assert_eq!(d.colocated(&p(1), &|_| false), None);
        assert_eq!(d.colocated(Path::new("/fake/other"), &|_| true), None);
        fs::remove_file(img).unwrap();
    }

    #[test]
    fn mbr() {
        let img = std::env::temp_dir().join(format!("psboot-mbr-{}", std::process::id()));
        let disk = |table: &str| {
            fs::File::create(&img).unwrap().set_len(64 << 20).unwrap();
            let mut c = Command::new("sfdisk").arg("--quiet").arg(&img).stdin(Stdio::piped()).spawn().unwrap();
            c.stdin.take().unwrap().write_all(table.as_bytes()).unwrap();
            assert!(c.wait().unwrap().success());
            Image(img.clone())
        };
        let d = disk("label: dos\nlabel-id: 0x1a2b3c4d\nsize=8MiB, type=83\nsize=8MiB, type=ef\n");
        assert_eq!(d.mbr("1a2b3c4d-02"), Some(PathBuf::from("/fake/p2")));
        assert_eq!(d.mbr("1A2B3C4D-0a"), Some(PathBuf::from("/fake/p10")));
        for no in ["1a2b3c4e-02", "1a2b3c4d", "1a2b3c4d-2", "1a2b3c4d-0002-4000-8000-000000000001"] {
            assert_eq!(d.mbr(no), None, "{no}");
        }
        // No signature.
        fs::File::options().write(true).open(&img).unwrap().write_all_at(&[0; 4], 440).unwrap();
        assert_eq!(d.mbr("00000000-02"), None);
        // A GPT's protective MBR.
        let d = disk("label: gpt\nsize=8MiB\n");
        fs::File::options().write(true).open(&img).unwrap().write_all_at(&[0x4d, 0x3c, 0x2b, 0x1a], 440).unwrap();
        assert_eq!(d.mbr("1a2b3c4d-01"), None);
        fs::remove_file(img).unwrap();
    }

    #[test]
    fn a_node_is_a_block_device() {
        let d = Image(PathBuf::from("/nonexistent"));
        let file = std::env::temp_dir().join(format!("psboot-node-{}", std::process::id()));
        fs::write(&file, "").unwrap();
        for not in ["/dev/null", "/tmp", file.to_str().unwrap(), "/nonexistent"] {
            assert_eq!(d.find(not, &|_| true), None, "{not}");
        }
        if Path::new("/dev/loop0").exists() {
            assert_eq!(d.find("/dev/loop0", &|_| true), Some(PathBuf::from("/dev/loop0")));
        }
        fs::remove_file(file).unwrap();
    }
}
