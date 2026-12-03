//! Roots on device mapper devices: LUKS volumes and LVM logical volumes, read from the disks and made
//! read-only, without cryptsetup or lvm.
pub mod dm;
#[cfg(feature = "luks")]
pub mod luks;
#[cfg(feature = "lvm")]
pub mod lvm;
