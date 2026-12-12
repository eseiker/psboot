//! Files in memory (psboot's root is a tmpfs): the downloads, the image, the initrd.
use crate::squashfs::Out;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use rustix::fd::OwnedFd;
use rustix::fs::{self, Mode, OFlags};
use sha2::{Digest, Sha256};

pub const DIR: &str = "/tmp/psboot-bootc";

pub fn tmp(name: &str) -> String {
    format!("{DIR}/{name}")
}

fn err(p: &str) -> impl Fn(rustix::io::Errno) -> String + '_ {
    move |e| format!("{p}: {e}")
}

pub fn open(p: &str) -> Result<OwnedFd, String> {
    fs::open(p, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).map_err(err(p))
}

/// A new, empty file.
pub fn create(p: &str) -> Result<OwnedFd, String> {
    let _ = fs::mkdir(DIR, Mode::from_raw_mode(0o700));
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC;
    fs::open(p, flags, Mode::from_raw_mode(0o600)).map_err(err(p))
}

pub fn remove(p: &str) {
    let _ = fs::unlink(p);
}

/// The file to `to`, a piece at a time.
fn each(p: &str, to: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
    let fd = open(p)?;
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let n = rustix::io::read(&fd, &mut chunk).map_err(err(p))?;
        if n == 0 {
            return Ok(());
        }
        to(&chunk[..n])?;
    }
}

/// The whole file, `max` bytes at most.
pub fn read(p: &str, max: usize) -> Result<Vec<u8>, String> {
    let mut b = vec![];
    each(p, &mut |c| {
        if b.len() + c.len() > max {
            return Err(format!("{p}: too big"));
        }
        b.extend_from_slice(c);
        Ok(())
    })?;
    Ok(b)
}

pub fn text(p: &str) -> Result<String, String> {
    String::from_utf8(read(p, 4 << 20)?).map_err(|_| format!("{p}: not text"))
}

pub fn write(p: &str, b: &[u8]) -> Result<(), String> {
    File(create(p)?).write_at(0, b)
}

/// "sha256:<hex>" of the file.
pub fn digest(p: &str) -> Result<String, String> {
    let mut hash = Sha256::new();
    each(p, &mut |c| {
        hash.update(c);
        Ok(())
    })?;
    Ok(format!("sha256:{}", hash.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

/// What /proc/meminfo says of `key` ("MemAvailable"), in bytes.
pub fn meminfo(key: &str) -> Option<u64> {
    let t = String::from_utf8(read("/proc/meminfo", 1 << 16).ok()?).ok()?;
    let l = t.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?;
    Some(l.split_whitespace().next()?.parse::<u64>().ok()? << 10)
}

pub struct File(pub OwnedFd);

impl Out for File {
    fn write_at(&mut self, mut at: u64, mut b: &[u8]) -> Result<(), String> {
        while !b.is_empty() {
            let n = rustix::io::pwrite(&self.0, b, at).map_err(|e| e.to_string())?;
            b = &b[n..];
            at += n as u64;
        }
        Ok(())
    }
}
