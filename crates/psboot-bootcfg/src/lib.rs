//! Other boot loaders' configurations, their Linux entries: SYSLINUX's (PXELINUX's, ISOLINUX's) and GRUB's.
#![no_std]
extern crate alloc;

pub mod grub;
pub mod syslinux;
