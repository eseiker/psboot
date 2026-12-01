//! kexec_file_load; PSBOOT_KEXEC names a kexec-tools stand-in for tests.
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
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
