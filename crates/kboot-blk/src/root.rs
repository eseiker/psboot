//! Finding a root: file systems by LABEL= and UUID=, GPT partitions by
//! PARTLABEL= and PARTUUID=, then by partition type. Stage-1 and the
//! payload each say where the disks are ([`Disks`]).
use crate::gpt::{self, ESP, Entry, LINUX_DATA, ROOT_X86_64, XBOOTLDR};
use crate::probe::{Fs, probe};
use std::fs;
use std::path::{Path, PathBuf};

/// The root of a USB drive: its partition's name, and its label unless the settings name one.
pub const USB_ROOT: &str = "ps5root";
/// The M.2 SSD's.
pub const M2_ROOT: &str = "ps5root-m2";
/// The M.2 SSD's ESP, for the composefs backend.
pub const M2_ESP: &str = "ps5esp-m2";

/// Where BLS entries may be: /boot on its own first, then a root.
pub const TYPES: [&str; 4] = [XBOOTLDR, ESP, ROOT_X86_64, LINUX_DATA];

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
            Some(("PARTLABEL", v)) => {
                by_part(&|e| e.name == v).or_else(|| by_fs(&|f| f.label == v).filter(|d| boots(d)))
            }
            Some(("PARTUUID", v)) => by_part(&|e| e.uuid.eq_ignore_ascii_case(v)),
            _ => Some(PathBuf::from(spec)).filter(|d| d.exists()),
        }
    }

    /// The XBOOTLDR, else the ESP, that boots on the disk with dev on it:
    /// where bootc's composefs backend puts the entries of the root on dev.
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
        let dir = sys().join(disk.file_name()?);
        fs::read_dir(dir)
            .ok()?
            .flatten()
            .find(|c| fs::read_to_string(c.path().join("partition")).is_ok_and(|p| p.trim() == n.to_string()))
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
    fn colocated() {
        let img = std::env::temp_dir().join(format!("ps5-bootc-common-colocated-{}", std::process::id()));
        fs::File::create(&img).unwrap().set_len(64 << 20).unwrap();
        let mut c = Command::new("sfdisk").arg("--quiet").arg(&img).stdin(Stdio::piped()).spawn().unwrap();
        let table =
            format!("label: gpt\nsize=8MiB, type={ROOT_X86_64}\nsize=8MiB, type={ESP}\nsize=8MiB, type={ESP}\n");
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
}
