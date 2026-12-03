//! A kexec boot loader's parts that know no platform: roots, their BLS
//! entries, kexec.
pub mod addon;
pub mod bios;
pub mod bls;
pub mod config;
pub mod cpio;
pub mod disk;
pub mod dm;
pub mod efi;
pub mod firmware;
#[cfg(feature = "handoff")]
pub mod handoff;
pub mod icon;
pub mod image;
pub use psboot_json as json;
pub mod kexec;
#[cfg_attr(not(feature = "luks"), path = "off/luks.rs")]
pub mod luks;
#[cfg_attr(not(feature = "lvm"), path = "off/lvm.rs")]
pub mod lvm;
pub mod modules;
pub mod sig;
pub mod so;
pub mod uki;

use std::fs;
use std::sync::OnceLock;

/// Where a root is mounted while it is looked at.
pub const MNT: &str = "/mnt";

/// Connections, in ps5-linux-loader's ps5-bt-sync.json layout with Wi-Fi networks added ([`json`]): this one
/// in the initramfs is what a payload that loads psboot from memory hands over; [`CONNECTION`] on a disk.
pub const HANDOFF: &str = "/psboot/connection.json";

/// Below the file system with psboot/ (the OS's /boot, say): pairings and networks put there by hand, and the
/// pairings made in the menu.
pub const CONNECTION: &str = "psboot/connection.json";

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

/// The last `psboot.<key>=` or `<name>.<key>=` on [`cmdline`].
pub fn option(key: &str) -> Option<String> {
    let s = cmdline();
    s.split_whitespace().rev().find_map(|a| {
        let (k, v) = a.split_once('=')?;
        let k = k.strip_prefix("psboot.").or_else(|| k.strip_prefix(name())?.strip_prefix('.'))?;
        (k == key).then(|| v.to_string())
    })
}

/// The kernel command line (PSBOOT_CMDLINE stands in for it in tests), then psboot/config's words,
/// then psboot/once's.
pub fn cmdline() -> String {
    [kernel_cmdline(), config::words().join(" "), config::once_words().join(" ")].join(" ")
}

/// The part of [`cmdline`] that whoever started psboot gave it.
pub fn kernel_cmdline() -> String {
    let own =
        std::env::var("PSBOOT_CMDLINE").unwrap_or_else(|_| fs::read_to_string("/proc/cmdline").unwrap_or_default());
    own.trim().to_string()
}
