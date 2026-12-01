//! A host that boots the kernel instead of kexec (psboot in a browser).
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::FromRawFd;
use std::path::Path;

/// Hands the kernel to the host on vsock `port` (CID 2) instead of kexec,
/// then restarts: the host boots it, as unkernel's page does for a kernel
/// compiled to WebAssembly. Sends "psboot 1\n", then the kernel, initrd and
/// command line, each its length (u64, little-endian) and bytes; the host
/// answers "ok\n" or why it will not. Does not return when it works.
pub fn boot(port: u32, kernel: &Path, initrd: &Path, cmdline: &str, before: &dyn Fn()) -> io::Result<()> {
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
    crate::disk::umount(c"/mnt");
    before();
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
