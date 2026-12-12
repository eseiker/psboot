//! bootc's systems. ostree: an entry's tree is the deployment its ostree= links to, whose name stays after
//! updates. composefs: composefs= names the image, which is the id; the tree is the image itself.
use psboot_core::bls::Layout;
use std::fs;
use std::path::{Path, PathBuf};

pub struct Bootc;

/// Kernel arguments of a system that booted this way that are no other entry's to get.
pub const NOT_PASSED: &[&str] = &["ostree", "composefs", "composefs.digest"];

fn arg<'a>(args: &[&'a str], key: &str) -> Option<&'a str> {
    args.iter().find_map(|a| a.strip_prefix(key))
}

impl Layout for Bootc {
    fn id(&self, root: &Path, args: &[&str]) -> Option<String> {
        let deployment = arg(args, "ostree=")
            .and_then(|p| fs::read_link(root.join(p.trim_start_matches('/'))).ok())
            .and_then(|l| Some(l.file_name()?.to_string_lossy().into_owned()));
        deployment.or_else(|| arg(args, "composefs=").map(String::from))
    }

    fn tree(&self, args: &[&str]) -> Option<String> {
        arg(args, "ostree=").map(String::from)
    }

    /// ostree's deployments. composefs' are EROFS images, and its state/deploy holds only their /etc.
    fn trees(&self, top: &Path) -> Vec<PathBuf> {
        let dirs = |p: PathBuf| fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
        dirs(top.join("ostree/deploy")).into_iter().flat_map(|os| dirs(os.join("deploy"))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_trees() {
        let d = std::env::temp_dir().join(format!("psboot-bootc-{}", std::process::id()));
        fs::create_dir_all(d.join("ostree/boot.1/os/abc")).unwrap();
        std::os::unix::fs::symlink("../../../deploy/os/deploy/abcdef.0", d.join("ostree/boot.1/os/abc/0")).unwrap();
        let ostree = ["ostree=/ostree/boot.1/os/abc/0", "rw"];
        assert_eq!(Bootc.id(&d, &ostree), Some("abcdef.0".into()));
        assert_eq!(Bootc.tree(&ostree), Some("/ostree/boot.1/os/abc/0".into()));
        assert_eq!(
            (Bootc.id(&d, &["composefs=fed", "quiet"]), Bootc.tree(&["composefs=fed"])),
            (Some("fed".into()), None)
        );
        assert_eq!(Bootc.id(&d, &["root=/dev/sda2"]), None);
        fs::create_dir_all(d.join("ostree/deploy/fedora/deploy/abc.0")).unwrap();
        assert_eq!(Bootc.trees(&d), [d.join("ostree/deploy/fedora/deploy/abc.0")]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn composefs() {
        let d = std::env::temp_dir().join(format!("psboot-bootc-cfs-{}", std::process::id()));
        fs::create_dir_all(d.join("composefs/images")).unwrap();
        fs::write(d.join("composefs/images/fed"), "").unwrap();
        fs::create_dir_all(d.join("state/deploy/fed/etc")).unwrap();
        assert!(Bootc.trees(&d).is_empty());
        fs::remove_dir_all(d).unwrap();
    }
}
