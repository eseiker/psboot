//! Firmware from an OS on a disk: the kernel looks in its firmware
//! directory for what the initramfs lacks, so plugins need not carry it.
//! Not locked down (Secure Boot): nothing unsigned on a disk is loaded then.
use crate::disk::{peek_as, umount};
use crate::{log, text};
use psboot_blk::probe::probe;
use psboot_blk::root::{Disks, Sysfs};
use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;

const AT: &CStr = c"/run/psboot-firmware";

const PATH: &str = "/sys/module/firmware_class/parameters/path";

/// Mounts the first file system with a firmware directory, of `first`
/// then of the others, and points the kernel at it; true when one has,
/// now or before. Locked down none does.
pub fn from(first: &[PathBuf]) -> bool {
    if crate::kexec::locked_down() {
        static SAID: Once = Once::new();
        SAID.call_once(|| log!("Secure Boot: no firmware from the systems on the disks"));
        return false;
    }
    if fs::read_to_string(PATH).is_ok_and(|p| !p.trim().is_empty()) {
        return true;
    }
    fs::create_dir_all(text(AT)).ok();
    let mut others = Sysfs.devices();
    others.retain(|d| !first.contains(d));
    for dev in first.iter().chain(&others) {
        if probe(dev).is_none_or(|f| peek_as(dev, AT, true, Some(f.kind)).is_err()) {
            continue;
        }
        if let Some(dir) = find(Path::new(text(AT)))
            && fs::write(PATH, dir.as_os_str().as_encoded_bytes()).is_ok()
        {
            log!("firmware from {}", dev.display());
            return true;
        }
        umount(AT);
    }
    false
}

/// Before the root is mounted to boot it.
pub fn release() {
    let _ = fs::write(PATH, "\n");
    umount(AT);
}

/// (usr/)lib/firmware in the tree, in a btrfs subvolume of it, or in a tree a [`crate::bls::Layout`] knows.
fn find(top: &Path) -> Option<PathBuf> {
    let dirs = |p: PathBuf| fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let trees = [top.to_path_buf()].into_iter().chain(dirs(top.to_path_buf())).chain(crate::bls::trees(top));
    trees.flat_map(|t| [t.join("usr/lib/firmware"), t.join("lib/firmware")]).find(|d| d.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trees() {
        let top = std::env::temp_dir().join(format!("psboot-fw-{}", std::process::id()));
        let d = top.join("usr/lib/firmware");
        fs::create_dir_all(top.join("root/usr/lib/firmware")).unwrap();
        assert_eq!(find(&top), Some(top.join("root/usr/lib/firmware")));
        fs::create_dir_all(&d).unwrap();
        assert_eq!(find(&top), Some(d));
        fs::remove_dir_all(top.join("usr")).unwrap();
        assert_eq!(find(&top), Some(top.join("root/usr/lib/firmware")));
        fs::remove_dir_all(top).unwrap();
    }
}
