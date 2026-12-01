//! kexec_file_load, or a host that boots the kernel for it; PSBOOT_KEXEC
//! names a kexec-tools stand-in for tests.
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;
use std::process::Command;

// The libc crate has no SYS_kexec_file_load for musl on arm64.
#[cfg(target_arch = "aarch64")]
const SYS_KEXEC_FILE_LOAD: libc::c_long = 294;
#[cfg(not(target_arch = "aarch64"))]
const SYS_KEXEC_FILE_LOAD: libc::c_long = libc::SYS_kexec_file_load;

/// A WebAssembly module: a kernel only a host such as unkernel's boots.
pub fn is_wasm(kernel: &Path) -> bool {
    let mut magic = [0u8; 4];
    File::open(kernel).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == *b"\0asm"
}

pub fn load(kernel: &Path, initrd: &Path, cmdline: &str) -> io::Result<()> {
    if let Ok(k) = std::env::var("PSBOOT_KEXEC") {
        let st = Command::new(&k)
            .arg("-l")
            .arg(kernel)
            .arg(format!("--initrd={}", initrd.display()))
            .arg(format!("--command-line={cmdline}"))
            .status()?;
        return if st.success() { Ok(()) } else { Err(io::Error::other("kexec -l failed")) };
    }
    if is_wasm(kernel) {
        return Err(io::Error::other("a WebAssembly kernel: it boots in a browser, through <prefix>.handoff="));
    }
    let kernel = crate::image::plain(kernel, Path::new("/tmp/psboot"))?;
    let (k, i) = (File::open(kernel)?, File::open(initrd)?);
    let c = CString::new(cmdline).map_err(io::Error::other)?;
    let r = unsafe {
        libc::syscall(
            SYS_KEXEC_FILE_LOAD,
            k.as_raw_fd(),
            i.as_raw_fd(),
            c.as_bytes_with_nul().len(),
            c.as_ptr(),
            0 as libc::c_ulong,
        )
    };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Whether the kernel is locked down, as Secure Boot makes it: kexec then
/// loads only kernels signed by a key it trusts.
pub fn locked_down() -> bool {
    let p = Path::new("/sys/kernel/security/lockdown");
    if !p.exists() {
        unsafe {
            libc::mount(
                c"securityfs".as_ptr(),
                c"/sys/kernel/security".as_ptr(),
                c"securityfs".as_ptr(),
                0,
                std::ptr::null(),
            )
        };
    }
    std::fs::read_to_string(p).is_ok_and(|s| !s.contains("[none]"))
}

/// Does not return when it works. `before` runs once the kernel is loaded.
pub fn exec(kernel: &Path, initrd: &Path, cmdline: &str, before: &dyn Fn()) -> io::Result<()> {
    load(kernel, initrd, cmdline)?;
    crate::disk::umount(c"/mnt");
    before();
    if let Ok(k) = std::env::var("PSBOOT_KEXEC") {
        Command::new(&k).arg("-e").status()?;
        return Err(io::Error::other("kexec -e returned"));
    }
    unsafe { libc::reboot(libc::LINUX_REBOOT_CMD_KEXEC) };
    Err(io::Error::last_os_error())
}

/// Hands the kernel to the host on vsock `port` (CID 2) instead of kexec,
/// then restarts: the host boots it, as unkernel's page does for a kernel
/// compiled to WebAssembly. Sends "psboot 1\n", then the kernel, initrd and
/// command line, each its length (u64, little-endian) and bytes; the host
/// answers "ok\n" or why it will not. Does not return when it works.
pub fn hand_off(port: u32, kernel: &Path, initrd: &Path, cmdline: &str, before: &dyn Fn()) -> io::Result<()> {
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
