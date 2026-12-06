//! How a root's file system may be laid out, where that moves the files its entries name.

/// A layout of a root's file system: the path an entry's file has on a root laid out so.
pub trait FsLayout: Sync {
    /// `p` (relative to /boot or the root) on a root laid out so; None when this layout does not move it.
    fn path<'a>(&self, p: &'a str) -> Option<&'a str>;
}

/// btrfs mounted as the subvolume with the entries ([`crate::disk`] finds it), whose entries name their files
/// from the top level: /root/boot/vmlinuz on Fedora, whose root subvolume is `root`.
pub struct BtrfsSubvolume;

impl FsLayout for BtrfsSubvolume {
    fn path<'a>(&self, p: &'a str) -> Option<&'a str> {
        p.split_once('/').map(|(_, rest)| rest)
    }
}

/// The layouts tried, in order, after the path as it is.
const LAYOUTS: [&dyn FsLayout; 1] = [&BtrfsSubvolume];

/// The paths `p` may have on a root: as it is, then as each layout has it.
pub fn paths(p: &str) -> impl Iterator<Item = &str> {
    std::iter::once(p).chain(LAYOUTS.iter().filter_map(move |l| l.path(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn btrfs_subvolume() {
        assert_eq!(paths("root/boot/vmlinuz").collect::<Vec<_>>(), ["root/boot/vmlinuz", "boot/vmlinuz"]);
        assert_eq!(paths("vmlinuz").collect::<Vec<_>>(), ["vmlinuz"]);
    }
}
