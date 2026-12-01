//! A kexec boot loader's parts that know no platform: roots, their BLS
//! entries, kexec.
pub mod bls;
pub mod disk;
pub mod dm;
pub mod icon;
pub mod image;
pub mod kexec;
pub mod luks;
pub mod lvm;
pub mod modules;
pub mod uki;

use std::fs;
use std::sync::OnceLock;

/// Where a root is mounted while it is looked at.
pub const MNT: &str = "/mnt";

static NAME: OnceLock<&'static str> = OnceLock::new();

/// The name in front of every line it prints.
pub fn set_name(name: &'static str) {
    let _ = NAME.set(name);
}

pub fn name() -> &'static str {
    NAME.get().copied().unwrap_or("psboot")
}

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { println!("{}: {}", $crate::name(), format!($($a)*)) };
}

/// The kernel command line; PSBOOT_CMDLINE stands in for it in tests.
pub fn cmdline() -> String {
    std::env::var("PSBOOT_CMDLINE").unwrap_or_else(|_| fs::read_to_string("/proc/cmdline").unwrap_or_default())
}
