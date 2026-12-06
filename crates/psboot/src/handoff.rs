//! psboot.handoff=vsock:<port>: a host boots the entry instead of kexec, on this kernel's disks (psboot in a
//! browser: unkernel's page, for a kernel compiled to WebAssembly).
use crate::{Boot, Plugin, disk, fail, log, stop};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::FromRawFd;
use std::path::Path;

pub struct Handoff;

/// A port psboot.handoff= names; locked down, only the kernel command line's.
pub(crate) fn port() -> Option<u32> {
    crate::signed_option("handoff")?.strip_prefix("vsock:")?.parse().ok().filter(|&p| p != libc::VMADDR_PORT_ANY)
}

fn is_wasm(kernel: &Path) -> bool {
    let mut magic = [0u8; 4];
    File::open(kernel).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == *b"\0asm"
}

impl Plugin for Handoff {
    fn name(&self) -> &'static str {
        "handoff"
    }

    fn options(&self) -> &'static [&'static str] {
        &["handoff"]
    }

    /// root= by its node: udev names the host's disks (unkernel's wd*) by neither UUID nor label.
    fn prepare(&self, b: &mut Boot) {
        if port().is_none() {
            return;
        }
        for a in b.options.iter_mut() {
            let named = a.strip_prefix("root=").filter(|s| !s.starts_with("/dev/") || s.starts_with("/dev/disk/"));
            if let Some(n) = named.and_then(disk::node) {
                log!("{a} is {}", n.display());
                *a = format!("root={}", n.display());
            }
        }
    }

    fn boot(&self, b: &Boot) {
        let Some(port) = port() else {
            if is_wasm(&b.kernel) {
                fail(format!("{}: a WebAssembly kernel boots in a browser, through psboot.handoff=", b.file.display()));
            }
            return;
        };
        let err = hand(port, &b.kernel, &b.initrd, &b.options.join(" ")).unwrap_err();
        fail(format!("cannot hand {} to the host: {err}", b.file.display()))
    }
}

/// Sends "psboot 1\n", then the kernel, initrd and command line, each its length (u64, little-endian) and
/// bytes, to the host on vsock `port` (CID 2); the host answers "ok\n" or why it will not. Then restarts,
/// for the host to boot it: does not return when it works.
fn hand(port: u32, kernel: &Path, initrd: &Path, cmdline: &str) -> io::Result<()> {
    let mut s = vsock(port)?;
    s.write_all(b"psboot 1\n")?;
    for f in [kernel, initrd] {
        let mut f = File::open(f)?;
        s.write_all(&f.metadata()?.len().to_le_bytes())?;
        io::copy(&mut f, &mut s)?;
    }
    s.write_all(&(cmdline.len() as u64).to_le_bytes())?;
    s.write_all(cmdline.as_bytes())?;
    let mut answer = String::new();
    s.read_to_string(&mut answer)?;
    if answer.trim_end() != "ok" {
        return Err(io::Error::other(format!("the host will not boot it: {}", answer.trim_end())));
    }
    disk::umount(psboot_core::MNT_C);
    stop();
    unsafe { libc::sync() };
    unsafe { libc::reboot(libc::RB_AUTOBOOT) };
    Err(io::Error::last_os_error())
}

/// Connected to the host; the host may start listening after this kernel starts.
fn vsock(port: u32) -> io::Result<File> {
    let mut tries = 20;
    loop {
        match connect(port) {
            Err(e) if tries > 0 && matches!(e.raw_os_error(), Some(libc::ECONNREFUSED | libc::ECONNRESET)) => {
                tries -= 1;
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            r => return r,
        }
    }
}

fn connect(port: u32) -> io::Result<File> {
    let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let s = unsafe { File::from_raw_fd(fd) };
    let mut a: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    a.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    a.svm_cid = libc::VMADDR_CID_HOST;
    a.svm_port = port;
    let len = std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t;
    if unsafe { libc::connect(fd, &a as *const _ as *const libc::sockaddr, len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(s)
}
