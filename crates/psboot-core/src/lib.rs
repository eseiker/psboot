//! A kexec boot loader's parts that know no platform: roots, their BLS entries, kexec.
pub mod bls;
pub mod chid;
pub mod config;
pub mod cpio;
pub mod devicetree;
pub mod disk;
pub mod efivar;
pub mod extras;
pub mod fdt;
pub mod firmware;
pub mod fslayout;
pub mod home;
pub mod icon;
pub mod image;
pub mod kexec;
pub mod modules;
pub mod rooted;
pub mod seed;
pub mod tpm;
pub mod uki;

use std::ffi::CStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

/// Where a root is mounted while it is looked at.
pub const MNT_C: &CStr = c"/mnt";
/// [`MNT_C`] as text.
pub const MNT: &str = text(MNT_C);

/// Where psboot writes the files it boots: kernels and initrds split out of UKIs, a uki-url's image, joined initrds.
pub const SCRATCH: &str = "/tmp/psboot";

/// Where efivarfs is.
pub(crate) const EFIVARS: &CStr = c"/sys/firmware/efi/efivars";

/// A mount point as text: each is named once, as mount(2) takes it.
pub(crate) const fn text(at: &CStr) -> &str {
    match at.to_str() {
        Ok(s) => s,
        Err(_) => panic!("a mount point that is not text"),
    }
}

/// Where themes and icon packs are, from the initramfs, plugins or psboot's directory ([`home`]).
pub const SHARE: &str = "usr/share/psboot";

static NAME: OnceLock<&'static str> = OnceLock::new();

/// A boolean as systemd writes one.
pub fn boolean(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "1" | "yes" | "y" | "true" | "t" | "on" => Some(true),
        "0" | "no" | "n" | "false" | "f" | "off" => Some(false),
        _ => None,
    }
}

/// The name in front of every line it prints.
pub fn set_name(name: &'static str) {
    let _ = NAME.set(name);
}

pub fn name() -> &'static str {
    NAME.get().copied().unwrap_or("psboot")
}

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { $crate::say(&format!($($a)*)) };
}

/// A line for the kernel's log alone (dmesg), at its debug level: what psboot passed over, and why.
#[macro_export]
macro_rules! debug {
    ($($a:tt)*) => { $crate::say_debug(&format!($($a)*)) };
}

pub fn say_debug(line: &str) {
    if shows(LEVEL.load(Ordering::Relaxed), DEBUG) {
        return say(line);
    }
    let _ = kmsg(7, line);
}

/// The most of a line one record of the kernel's log takes, under its own limit with the prefix.
const RECORD: usize = 900;

fn kmsg(level: u8, line: &str) -> io::Result<()> {
    records(&mut fs::OpenOptions::new().write(true).open("/dev/kmsg")?, level, line)
}

/// One write(2) is one record in /dev/kmsg, its level in front: a long line goes as several.
fn records(k: &mut impl io::Write, level: u8, line: &str) -> io::Result<()> {
    let mut rest = line;
    loop {
        let mut n = rest.len().min(RECORD);
        while !rest.is_char_boundary(n) {
            n -= 1;
        }
        let (part, more) = rest.split_at(n);
        k.write_all(format!("<{level}>{}: {part}", name()).as_bytes())?;
        if more.is_empty() {
            return Ok(());
        }
        rest = more;
    }
}

static LOUD: AtomicBool = AtomicBool::new(false);

const INFO: u8 = 6;
const DEBUG: u8 = 7;

/// loader.conf's log-level, as syslog numbers it.
static LEVEL: AtomicU8 = AtomicU8::new(INFO);

/// A log level by systemd-boot's name for it: of psboot's lines, [`log!`]'s are `info` and [`debug!`]'s `debug`.
pub fn level(name: &str) -> Option<u8> {
    let names = ["emerg", "alert", "crit", "err", "warning", "notice", "info", "debug"];
    names.iter().position(|n| *n == name).map(|l| l as u8)
}

/// Whether a line of level `line` shows when `most` is the level set: systemd-boot's rule.
fn shows(most: u8, line: u8) -> bool {
    line <= most
}

/// The most that shows from now on ([`level`]): below `info`, [`log!`]'s lines are in the kernel's log only, as
/// with psboot.quiet=1, until [`loud`]; with `debug`, [`debug!`]'s go where [`log!`]'s do.
pub fn set_level(level: u8) {
    LEVEL.store(level, Ordering::Relaxed);
}

static HEARD: OnceLock<fn(&str)> = OnceLock::new();

/// Every line of [`log!`] goes to `f` too, as it is given: a screen that shows the log itself.
pub fn listen(f: fn(&str)) {
    let _ = HEARD.set(f);
}

/// A line of [`log!`]: on the console, or with psboot.quiet=1 on the kernel's command line only in the kernel's
/// log (a boot logo stays) until [`loud`]. Not psboot/config's: reading it logs.
pub fn say(line: &str) {
    if let Some(f) = HEARD.get() {
        f(line);
    }
    let low = !shows(LEVEL.load(Ordering::Relaxed), INFO) && !LOUD.load(Ordering::Relaxed);
    // Below the console's own level without `quiet`: only in the kernel's log.
    if (hushed() && kmsg(5, line).is_ok()) || (low && kmsg(7, line).is_ok()) {
        return;
    }
    println!("{}: {line}", name());
}

/// psboot.quiet=1 on the kernel's command line, and no [`loud`] yet.
pub fn hushed() -> bool {
    !LOUD.load(Ordering::Relaxed) && kernel_option("quiet").as_deref().and_then(boolean) == Some(true)
}

/// [`log!`] on the console from now on: a shell has it, or something failed.
pub fn loud() {
    LOUD.store(true, Ordering::Relaxed);
}

/// The last `psboot.<key>=` on [`cmdline`].
pub fn option(key: &str) -> Option<String> {
    option_in(&cmdline(), key)
}

/// The last `psboot.<key>=` on [`kernel_cmdline`] alone.
pub fn kernel_option(key: &str) -> Option<String> {
    option_in(&kernel_cmdline(), key)
}

fn option_in(s: &str, key: &str) -> Option<String> {
    s.split_whitespace().rev().find_map(|a| {
        let (k, Some(v)) = config::key_value(a) else { return None };
        (k.strip_prefix("psboot.")? == key).then(|| v.to_string())
    })
}

/// The kernel command line (PSBOOT_CMDLINE stands in for it in tests), then the words of psboot's config,
/// then PsbootOptionsOneShot's psboot ones. Locked down the kernel's come last, so they win: the others are not
/// signed.
pub fn cmdline() -> String {
    let other = [config::words(), config::once_words()].concat().join(" ");
    let words = if kexec::locked_down() { [other, kernel_cmdline()] } else { [kernel_cmdline(), other] };
    words.join(" ").trim().to_string()
}

static KERNEL_CMDLINE: Mutex<Option<String>> = Mutex::new(None);

/// The part of [`cmdline`] that whoever started psboot gave it: [`set_kernel_cmdline`]'s, else /proc/cmdline.
pub fn kernel_cmdline() -> String {
    static PROC: OnceLock<String> = OnceLock::new();
    let proc = || PROC.get_or_init(|| fs::read_to_string("/proc/cmdline").unwrap_or_default()).clone();
    let set = KERNEL_CMDLINE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    set.or_else(|| std::env::var("PSBOOT_CMDLINE").ok()).unwrap_or_else(proc).trim().to_string()
}

/// Has [`kernel_cmdline`] give `line` from now on: for a program that starts psboot with a command line of its own.
pub fn set_kernel_cmdline(line: &str) {
    *KERNEL_CMDLINE.lock().unwrap_or_else(|e| e.into_inner()) = Some(line.to_string());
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

/// Every zstd frame of `b`, as zstd -d gives them; an error past `cap` bytes. A frame's checksum is not checked.
pub fn unzstd(mut b: &[u8], cap: u64) -> io::Result<Vec<u8>> {
    use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
    let mut out = vec![];
    while !b.is_empty() {
        match ruzstd::decoding::StreamingDecoder::new(&mut b) {
            Ok(frame) => out.extend(read_all(frame, cap - out.len() as u64)?),
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame { length, .. })) => {
                b = b.get(length as usize..).ok_or(io::ErrorKind::UnexpectedEof)?
            }
            Err(e) => return Err(io::Error::other(e)),
        }
    }
    Ok(out)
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

/// What unpacking (a plugin, a kernel) may come to: half the memory that is free.
pub fn room() -> u64 {
    meminfo("MemAvailable").map_or(512 << 20, |m| m / 2)
}

/// Mounts efivarfs, unless it is (it has variables).
pub fn efivarfs() {
    if fs::read_dir(text(EFIVARS)).is_ok_and(|mut d| d.next().is_some()) {
        return;
    }
    let _ = disk::sys_mount(Some(c"efivarfs"), EFIVARS, Some(c"efivarfs"), 0, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Writes(Vec<Vec<u8>>);

    impl io::Write for Writes {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.push(b.to_vec());
            Ok(b.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_kernel_command_line_set_stands_in_for_the_kernel_s() {
        set_kernel_cmdline(" ro psboot.set-test=1 ");
        assert_eq!(kernel_cmdline(), "ro psboot.set-test=1");
        assert_eq!(kernel_option("set-test").as_deref(), Some("1"));
    }

    #[test]
    fn a_line_is_one_record_with_its_level() {
        let mut k = Writes(vec![]);
        records(&mut k, 5, "root: /dev/sda2").unwrap();
        assert_eq!(k.0, [format!("<5>{}: root: /dev/sda2", name()).into_bytes()]);
    }

    #[test]
    fn log_levels_as_systemd_boot_names_and_shows_them() {
        assert_eq!(
            [level("emerg"), level("warning"), level("info"), level("debug")],
            [Some(0), Some(4), Some(6), Some(7)]
        );
        assert_eq!([level("INFO"), level("trace"), level("")], [None; 3]);
        // log!'s lines are info, debug!'s debug.
        assert_eq!(
            [shows(6, INFO), shows(6, DEBUG), shows(7, DEBUG), shows(5, INFO), shows(0, INFO)],
            [true, false, true, false, false]
        );
    }

    #[test]
    fn a_long_line_is_cut_between_characters() {
        let mut k = Writes(vec![]);
        let line = format!("a{}", "가".repeat(RECORD));
        records(&mut k, 7, &line).unwrap();
        assert_eq!(k.0.len(), 4);
        let prefix = format!("<7>{}: ", name());
        let parts: Vec<&str> =
            k.0.iter().map(|w| std::str::from_utf8(w).unwrap().strip_prefix(&prefix).unwrap()).collect();
        assert!(parts.iter().all(|p| p.len() <= RECORD));
        assert_eq!(parts.concat(), line);
    }
}
