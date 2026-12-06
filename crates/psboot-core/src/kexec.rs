//! kexec_file_load, and whether the kernel is locked down.
use crate::disk::{sys_mount, umount};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

// The libc crate has no SYS_kexec_file_load for musl on arm64.
#[cfg(target_arch = "aarch64")]
const SYS_KEXEC_FILE_LOAD: libc::c_long = 294;
#[cfg(not(target_arch = "aarch64"))]
const SYS_KEXEC_FILE_LOAD: libc::c_long = libc::SYS_kexec_file_load;

/// A kexec-tools stand-in that tests name in PSBOOT_KEXEC; never one when the kernel is locked down.
fn stand_in() -> Option<String> {
    std::env::var("PSBOOT_KEXEC").ok().filter(|_| !locked_down())
}

pub fn load(kernel: &Path, initrd: &Path, cmdline: &str) -> io::Result<()> {
    if let Some(k) = stand_in() {
        let st = Command::new(&k)
            .arg("-l")
            .arg(kernel)
            .arg(format!("--initrd={}", initrd.display()))
            .arg(format!("--command-line={cmdline}"))
            .status()?;
        return if st.success() { Ok(()) } else { Err(io::Error::other("kexec -l failed")) };
    }
    let kernel = crate::image::plain(kernel, Path::new(crate::SCRATCH))?;
    if let Some(dtb) = crate::devicetree::take().filter(|_| cfg!(target_arch = "aarch64")) {
        match crate::devicetree::load(&kernel, initrd, cmdline, &dtb) {
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
                crate::log!("kexec_load refused the entry's DeviceTree (locked down?): booting with the firmware's")
            }
            r => return r,
        }
    }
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

/// Forgets the kernel loaded.
pub fn unload() {
    if let Some(k) = stand_in() {
        let _ = Command::new(&k).arg("-u").status();
        return;
    }
    // KEXEC_FILE_UNLOAD.
    unsafe { libc::syscall(SYS_KEXEC_FILE_LOAD, -1, -1, 0, 0, 1 as libc::c_ulong) };
}

/// Whether the kernel is locked down, as Secure Boot makes it: kexec then loads only kernels signed by a key it
/// trusts.
pub fn locked_down() -> bool {
    static LOCKED: OnceLock<bool> = OnceLock::new();
    *LOCKED.get_or_init(read_lockdown)
}

fn read_lockdown() -> bool {
    const AT: &CStr = c"/sys/kernel/security";
    let p = Path::new(crate::text(AT)).join("lockdown");
    if !p.exists() {
        let _ = sys_mount(Some(c"securityfs"), AT, Some(c"securityfs"), 0, None);
    }
    match std::fs::read_to_string(p) {
        Ok(s) => !s.contains("[none]"),
        // A kernel without securityfs does not say; its command line locked it down, or nothing did.
        Err(_) => locks(&crate::kernel_cmdline()),
    }
}

fn locks(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|a| matches!(a, "lockdown=integrity" | "lockdown=confidentiality"))
}

/// Does not return when it works. `loaded` runs once the kernel is loaded (its error unloads it), then `before`
/// once the root is unmounted.
pub fn exec(
    kernel: &Path,
    initrd: &Path,
    cmdline: &str,
    loaded: &dyn Fn() -> io::Result<()>,
    before: &dyn Fn(),
) -> io::Result<()> {
    load(kernel, initrd, cmdline)?;
    if let Err(e) = loaded() {
        unload();
        return Err(e);
    }
    umount(crate::MNT_C);
    before();
    if let Some(k) = stand_in() {
        Command::new(&k).arg("-e").status()?;
        return Err(io::Error::other("kexec -e returned"));
    }
    unsafe { libc::reboot(libc::LINUX_REBOOT_CMD_KEXEC) };
    Err(io::Error::last_os_error())
}

#[cfg(test)]
mod tests {
    #[test]
    fn locks() {
        assert!(super::locks("console=ttyS0 lockdown=integrity") && super::locks("lockdown=confidentiality quiet"));
        assert!(!super::locks("psboot.lockdown=integrity lockdown=none quiet"));
    }
}
