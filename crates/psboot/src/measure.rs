//! What systemd-boot, systemd-stub and the kernel's EFI stub measure into the TPM, which psboot measures for what
//! it kexecs when the machine has a TPM; psboot-stub told the system already (StubPcrKernelImage,
//! StubPcrKernelParameters, LoaderPcrSMBIOS), as Linux can no longer set them.
//!
//! - PCR 1: SMBIOS types 1, 2 and 11, when psboot is the boot loader.
//! - PCR 5: loader.conf, when psboot is the boot loader.
//! - PCR 9: the command line and the initrd, as the kernel's EFI stub, which kexec does not run.
//! - PCR 11: a UKI's sections, as systemd-stub; a kernel and initrd of a Type #1 entry as .linux and .initrd.
//! - PCR 12: a UKI's profile when not 0; the command line, unless it is the UKI's own with only its addons' and
//!   the SMBIOS one after it; each of those two; the addons' DeviceTrees; the credentials and configuration
//!   extensions beside it; the addons' microcode and initrds.
//! - PCR 13: the system extensions beside it.
//!
//! Not in the firmware's event log: Linux cannot add to it. When a measurement fails, each of these PCRs gets the
//! TCG's error separator, so that nothing sealed to them opens; when even that fails, psboot does not boot it.
use psboot_core::{efivar, extras, log, tpm, uki};
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// The UKI booted, and what systemd-stub would have added to it: the archives made of what is beside it, with
/// their PCRs, its addons, the SMBIOS command line.
pub struct Uki {
    pub path: PathBuf,
    /// What is split, read and measured: its copy in memory ([`staged`]).
    pub image: PathBuf,
    pub profile: u32,
    pub sets: Vec<(u32, Vec<u8>)>,
    pub addons: extras::Addons,
    pub smbios: Option<String>,
}

/// psboot is the boot loader: not one that started psboot-stub, which measured what it is.
fn loader() -> bool {
    efivar::there() && efivar::text("LoaderInfo").is_some_and(|i| i.starts_with("psboot"))
}

/// The firmware's TPM, as the stub or the boot loader told the system (LoaderTpm2ActivePcrBanks).
fn firmware_tpm() -> bool {
    efivar::there() && efivar::text("LoaderTpm2ActivePcrBanks").is_some_and(|b| banks(&b))
}

fn banks(text: &str) -> bool {
    u32::from_str_radix(text.trim_start_matches("0x"), 16).is_ok_and(|b| b != 0)
}

/// The TCG's EV_SEPARATOR for an error.
const ERROR: [u8; 4] = 1u32.to_le_bytes();

/// Measures what boots: `kernel`, `initrd` and `cmdline`, as loaded, and the UKI they came from if they did.
pub fn boot(kernel: &Path, initrd: &Path, cmdline: &str, uki: Option<&Uki>) -> io::Result<()> {
    if !tpm::there() {
        if firmware_tpm() {
            log!("the firmware has a TPM, but this kernel no driver for it: what boots is NOT measured into it");
        }
        return Ok(());
    }
    let loader = loader();
    let Err(e) = measure(kernel, initrd, cmdline, uki, loader) else { return Ok(()) };
    log!("cannot measure what boots into the TPM: {e}; marking its PCRs as failed");
    let own = [tpm::PLATFORM_CONFIG, tpm::BOOT_LOADER_CONFIG];
    let pcrs = [INITRD, tpm::KERNEL_BOOT, tpm::KERNEL_CONFIG, tpm::SYSEXTS].into_iter();
    for pcr in pcrs.chain(own.into_iter().filter(|_| loader)) {
        tpm::extend(pcr, &ERROR).map_err(|f| {
            io::Error::other(format!("cannot measure it into the TPM ({e}), nor mark PCR {pcr} as failed ({f})"))
        })?;
    }
    Ok(())
}

fn measure(kernel: &Path, initrd: &Path, cmdline: &str, uki: Option<&Uki>, loader: bool) -> io::Result<()> {
    let file = |p: &Path| psboot_core::open_file(p, 0);
    if loader {
        for s in extras::smbios_measured() {
            tpm::extend(tpm::PLATFORM_CONFIG, &s)?;
        }
        if let Some(c) = crate::bli::loader_conf() {
            tpm::extend(tpm::BOOT_LOADER_CONFIG, c.as_bytes())?;
        }
    }
    let options = efivar::utf16([cmdline]);
    match uki {
        Some(u) => {
            let mut f = file(&u.image)?;
            if u.profile > 0 {
                tpm::extend(tpm::KERNEL_CONFIG, &efivar::utf16([u.profile.to_string().as_str()]))?;
            }
            let own = uki::info_at(&mut f, u.profile)?.cmdline;
            uki::measured(&mut f, u.profile, psboot_core::chid::Machine::this(), |name, data| {
                tpm::extend(tpm::KERNEL_BOOT, &[name.as_bytes(), b"\0"].concat())?;
                tpm::extend_from(tpm::KERNEL_BOOT, data)
            })?;
            let added = [Some(&u.addons.cmdline), u.smbios.as_ref()].into_iter().flatten().filter(|a| !a.is_empty());
            let stub = [&own].into_iter().chain(added.clone()).flat_map(|a| a.split_whitespace());
            if !cmdline.split_whitespace().eq(stub) {
                tpm::extend(tpm::KERNEL_CONFIG, &options)?;
            }
            for a in added {
                tpm::extend(tpm::KERNEL_CONFIG, &efivar::utf16([a.as_str()]))?;
            }
            for tree in &u.addons.trees {
                tpm::extend(tpm::KERNEL_CONFIG, tree)?;
            }
            for (pcr, set) in &u.sets {
                tpm::extend(*pcr, set)?;
            }
            for a in u.addons.ucode.iter().rev().chain(&u.addons.initrds) {
                tpm::extend(tpm::KERNEL_CONFIG, a)?;
            }
        }
        None => {
            tpm::extend(tpm::KERNEL_BOOT, b".linux\0")?;
            tpm::extend_from(tpm::KERNEL_BOOT, file(kernel)?)?;
            tpm::extend(tpm::KERNEL_BOOT, b".initrd\0")?;
            tpm::extend_from(tpm::KERNEL_BOOT, file(initrd)?)?;
            tpm::extend(tpm::KERNEL_CONFIG, &options)?;
        }
    }
    tpm::extend(INITRD, &options)?;
    tpm::extend_from(INITRD, file(initrd)?)
}

/// The kernel's EFI stub's PCR.
const INITRD: u32 = 9;

/// `file`, or a copy of it in memory as `name` when it is on a device and a TPM measures it: a device read twice
/// could give kexec one file and the TPM another.
pub fn staged(file: &Path, name: &str) -> io::Result<PathBuf> {
    match tpm::there() {
        true => stage(file, &Path::new(psboot_core::SCRATCH).join(name), in_memory),
        false => Ok(file.to_path_buf()),
    }
}

fn stage(file: &Path, to: &Path, in_memory: impl Fn(&File) -> bool) -> io::Result<PathBuf> {
    let mut f = psboot_core::open_file(file, 0)?;
    if in_memory(&f) {
        return Ok(file.to_path_buf());
    }
    fs::create_dir_all(to.parent().unwrap_or(Path::new("/")))?;
    io::copy(&mut f, &mut File::create(to)?)?;
    Ok(to.to_path_buf())
}

fn in_memory(f: &File) -> bool {
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    let memory: [i64; 2] = [0x0102_1994, 0x8584_58f6]; // tmpfs, ramfs
    unsafe { libc::fstatfs(f.as_raw_fd(), &mut s) == 0 && memory.contains(&(s.f_type as i64)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_banks() {
        assert!(super::banks("0x00000002") && super::banks("0x0000000a"));
        assert!(!super::banks("0x00000000") && !super::banks("") && !super::banks("sha256"));
    }

    #[test]
    fn a_file_on_a_device_is_measured_as_copied() {
        let d = std::env::temp_dir().join(format!("psboot-measure-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let (file, to) = (d.join("vmlinuz"), d.join("scratch/kernel"));
        fs::write(&file, b"LOADED").unwrap();
        assert_eq!(stage(&file, &to, |_| true).unwrap(), file);
        assert!(!to.exists());
        assert_eq!(stage(&file, &to, |_| false).unwrap(), to);
        fs::write(&file, b"SECOND READ").unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"LOADED");
        assert!(stage(&d.join("none"), &to, |_| false).is_err());
        fs::remove_dir_all(d).unwrap();
    }
}
