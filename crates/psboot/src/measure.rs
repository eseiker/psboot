//! What systemd-boot, systemd-stub and the kernel's EFI stub measure into the TPM, which psboot measures for what
//! it kexecs when it is the boot loader and the machine has a TPM; psboot-stub told the system already
//! (StubPcrKernelImage, StubPcrKernelParameters, LoaderPcrSMBIOS), as Linux can no longer set them.
//!
//! - PCR 1: SMBIOS types 1, 2 and 11.
//! - PCR 5: loader.conf.
//! - PCR 9: the command line and the initrd, as the kernel's EFI stub, which kexec does not run.
//! - PCR 11: a UKI's sections, as systemd-stub; a kernel and initrd of a Type #1 entry as .linux and .initrd.
//! - PCR 12: a UKI's profile when not 0, the command line unless it is the UKI's own, the credentials and
//!   configuration extensions beside it.
//! - PCR 13: the system extensions beside it.
//!
//! Not in the firmware's event log: Linux cannot add to it.
use psboot_core::{efivar, extras, log, tpm, uki};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The UKI booted, and the archives made of what is beside it, with their PCRs.
struct Uki {
    path: PathBuf,
    profile: u32,
    sets: Vec<(u32, Vec<u8>)>,
}

static UKI: Mutex<Option<Uki>> = Mutex::new(None);

/// That what boots next is the UKI `path` (its profile), with `sets` beside it.
pub fn uki(path: &Path, profile: u32, sets: Vec<(u32, Vec<u8>)>) {
    *UKI.lock().unwrap() = Some(Uki { path: path.into(), profile, sets });
}

/// psboot is the boot loader, and there is a TPM.
fn wanted() -> bool {
    efivar::there() && efivar::text("LoaderInfo").is_some_and(|i| i.starts_with("psboot")) && tpm::there()
}

/// Measures what boots: `kernel`, `initrd` and `cmdline`, as loaded, and the UKI they came from if they did.
pub fn boot(kernel: &Path, initrd: &Path, cmdline: &str) {
    let uki = UKI.lock().unwrap().take();
    if !wanted() {
        return;
    }
    if let Err(e) = measure(kernel, initrd, cmdline, uki) {
        log!("cannot measure what boots into the TPM: {e}");
    }
}

fn measure(kernel: &Path, initrd: &Path, cmdline: &str, uki: Option<Uki>) -> io::Result<()> {
    let file = |p: &Path| psboot_core::open_file(p, 0);
    for s in extras::smbios_measured() {
        tpm::extend(tpm::PLATFORM_CONFIG, &s)?;
    }
    if let Some(c) = crate::bli::loader_conf() {
        tpm::extend(tpm::BOOT_LOADER_CONFIG, c.as_bytes())?;
    }
    let options = efivar::utf16([cmdline]);
    match uki {
        Some(u) => {
            let mut f = file(&u.path)?;
            if u.profile > 0 {
                tpm::extend(tpm::KERNEL_CONFIG, &efivar::utf16([u.profile.to_string().as_str()]))?;
            }
            let own = uki::info_at(&mut f, u.profile)?.cmdline;
            uki::measured(&mut f, u.profile, |name, data| {
                tpm::extend(tpm::KERNEL_BOOT, &[name.as_bytes(), b"\0"].concat())?;
                tpm::extend_from(tpm::KERNEL_BOOT, data)
            })?;
            if cmdline.trim() != own {
                tpm::extend(tpm::KERNEL_CONFIG, &options)?;
            }
            for (pcr, set) in &u.sets {
                tpm::extend(*pcr, set)?;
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
