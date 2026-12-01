//! kexec: into the entry picked, and `ps5boot load` for warm reboots.
use crate::cmdline;
use ps5_bt as bt;
use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn load(kernel: &Path, initrd: &Path, cmdline: &str) -> io::Result<()> {
    if let Ok(k) = std::env::var("PS5BOOT_KEXEC") {
        let st = Command::new(&k)
            .arg("-l")
            .arg(kernel)
            .arg(format!("--initrd={}", initrd.display()))
            .arg(format!("--command-line={cmdline}"))
            .status()?;
        return if st.success() {
            Ok(())
        } else {
            Err(io::Error::other("kexec -l failed"))
        };
    }
    let (k, i) = (File::open(kernel)?, File::open(initrd)?);
    let c = CString::new(cmdline).map_err(io::Error::other)?;
    let r = unsafe {
        libc::syscall(
            libc::SYS_kexec_file_load,
            k.as_raw_fd(),
            i.as_raw_fd(),
            c.as_bytes_with_nul().len(),
            c.as_ptr(),
            0 as libc::c_ulong,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Does not return when it works.
pub fn exec(kernel: &Path, initrd: &Path, cmdline: &str) -> io::Result<()> {
    load(kernel, initrd, cmdline)?;
    unsafe { libc::umount(c"/mnt".as_ptr()) };
    bt::stop();
    if let Ok(k) = std::env::var("PS5BOOT_KEXEC") {
        Command::new(&k).arg("-e").status()?;
        return Err(io::Error::other("kexec -e returned"));
    }
    unsafe { libc::reboot(libc::LINUX_REBOOT_CMD_KEXEC) };
    Err(io::Error::last_os_error())
}

/// Reboots kexec into stage-1, so they stay in Linux; `systemctl reboot ps5` is a
/// firmware reboot, back to the PS5 OS.
pub fn warm_reboot() -> Result<(), String> {
    if fs::read_to_string("/run/systemd/reboot-param").is_ok_and(|p| p.trim() == "ps5") {
        log!("reboot ps5: firmware reboot");
        return Ok(());
    }
    let b = PathBuf::from(std::env::var("PS5BOOT_EFI").unwrap_or_else(|_| "/boot/efi".into()));
    let (mut kernel, mut initrd) = (b.join("bzImage"), b.join("initrd.img"));
    let fat = fs::read_to_string(b.join("cmdline.txt")).ok();
    let args = match fat.filter(|_| kernel.is_file() && initrd.is_file()) {
        Some(c) => c.split_whitespace().collect::<Vec<_>>().join(" "),
        None => {
            let kver = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
            kernel = format!("/usr/lib/modules/{}/vmlinuz", kver.trim()).into();
            initrd = "/usr/lib/ps5-boot/stage1.img".into();
            let cmdline = cmdline();
            let root = cmdline
                .split_whitespace()
                .filter_map(|a| a.strip_prefix("root="))
                .next_back();
            let Some(root) = root.filter(|_| kernel.is_file() && initrd.is_file()) else {
                log!(
                    "no {}/bzImage and no {}, {} or root=; the reboot will not use kexec",
                    b.display(),
                    kernel.display(),
                    initrd.display()
                );
                return Ok(());
            };
            log!("no {}/bzImage, using {}", b.display(), kernel.display());
            format!("ps5boot.root={root}")
        }
    };
    load(&kernel, &initrd, &args).map_err(|e| format!("kexec: {e}"))
}
