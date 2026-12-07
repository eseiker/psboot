//! Where a root's file system moves the files its entries name.

/// The paths `p` (relative to /boot or the root) may have on a root mounted as the btrfs subvolume `subvolume`
/// (its path from the top level): as it is, then without the subvolume in front, for entries that name their
/// files from the top level (/root/boot/vmlinuz on a root in the subvolume `root`).
pub fn paths<'a>(p: &'a str, subvolume: Option<&str>) -> impl Iterator<Item = &'a str> {
    let inside = subvolume.and_then(|s| p.strip_prefix(s.trim_matches('/'))?.strip_prefix('/'));
    std::iter::once(p).chain(inside)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_the_top_level_only_in_a_subvolume() {
        let all = |p, s| paths(p, s).collect::<Vec<_>>();
        assert_eq!(all("root/boot/vmlinuz", Some("/root")), ["root/boot/vmlinuz", "boot/vmlinuz"]);
        assert_eq!(all("a/b/vmlinuz", Some("/a/b")), ["a/b/vmlinuz", "vmlinuz"]);
        assert_eq!(all("rootfs/vmlinuz", Some("/root")), ["rootfs/vmlinuz"]);
        assert_eq!(all("root/boot/vmlinuz", None), ["root/boot/vmlinuz"]);
        assert_eq!(all("EFI/Linux/a.efi", Some("/@")), ["EFI/Linux/a.efi"]);
    }
}
