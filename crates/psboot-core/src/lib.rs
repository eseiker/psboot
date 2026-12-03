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

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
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

/// A regular file opened to read: a link on a disk may lead to a FIFO or a device, which is an error, not a wait.
pub fn open_file(path: &Path, flags: i32) -> io::Result<File> {
    let f = File::options().read(true).custom_flags(flags | libc::O_NONBLOCK | libc::O_CLOEXEC).open(path)?;
    if f.metadata()?.is_file() { Ok(f) } else { Err(io::Error::other("not a regular file")) }
}

/// All that `r` gives; an error past `cap` bytes.
pub fn read_all(r: impl Read, cap: u64) -> io::Result<Vec<u8>> {
    let mut b = vec![];
    if r.take(cap.saturating_add(1)).read_to_end(&mut b)? as u64 > cap {
        return Err(io::Error::other(format!("more than {cap} bytes")));
    }
    Ok(b)
}

/// A small file of a disk that is not trusted: a regular file, not a link, of at most `cap` bytes.
pub fn read_file(path: impl AsRef<Path>, cap: u64) -> io::Result<Vec<u8>> {
    read_all(open_file(path.as_ref(), libc::O_NOFOLLOW)?, cap)
}

pub fn read_text(path: impl AsRef<Path>, cap: u64) -> io::Result<String> {
    String::from_utf8(read_file(path, cap)?).map_err(io::Error::other)
}

/// A /proc/meminfo value ("MemAvailable") in bytes.
pub fn meminfo(key: &str) -> Option<u64> {
    let s = fs::read_to_string("/proc/meminfo").ok()?;
    let kb =
        s.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.split_whitespace().next()?.parse::<u64>().ok());
    Some(kb? << 10)
}

/// What unpacking (an addon, a kernel) may come to: half the memory that is free.
pub fn room() -> u64 {
    meminfo("MemAvailable").map_or(512 << 20, |m| m / 2)
}
