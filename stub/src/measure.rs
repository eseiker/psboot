//! What systemd-stub measures of a UKI it starts: the profile's number unless 0 (PCR 12), the profile's sections,
//! each its name with a NUL and then its data (PCR 11), the arguments it was given and then the addons' (PCR 12),
//! as UCS-2 with a NUL. On x86, from the handover, what the kernel's EFI stub measures from its PE entry (PCR 9).
use crate::efi::{self, pages};
use crate::pe::Pe;
use crate::tpm::{self, PCR_KERNEL_IMAGE, PCR_KERNEL_PARAMETERS};
use crate::{Args, dt};
#[cfg(target_arch = "x86_64")]
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::BootServices;

/// systemd-stub's unified sections but .pcrsig, in its order; psboot-core's uki.rs has them too, for what psboot
/// measures itself.
const MEASURED: [&[u8]; 14] = [
    b".linux",
    b".osrel",
    b".cmdline",
    b".initrd",
    b".ucode",
    b".splash",
    b".dtb",
    b".uname",
    b".sbat",
    b".pcrpkey",
    b".profile",
    b".dtbauto",
    b".hwids",
    b".efifw",
];

/// Whether it measured the image, and the parameters.
pub unsafe fn measure(
    bs: &BootServices,
    this: Pe,
    profile: usize,
    machine: Option<&[u8]>,
    args: &Args,
) -> (bool, bool) {
    if unsafe { tpm::find(bs) }.is_none() {
        return (false, false);
    }
    let words = |w: &[u16]| unsafe { core::slice::from_raw_parts(w.as_ptr().cast::<u8>(), w.len() * 2) };
    let mut params = None;
    let mut add = |ok: bool| params = Some(params.unwrap_or(true) && ok);
    if profile > 0 {
        let mut n = [0u16; 11];
        let len = (profile.ilog10() + 1) as usize;
        let mut p = profile;
        for i in (0..len).rev() {
            n[i] = b'0' as u16 + (p % 10) as u16;
            p /= 10;
        }
        add(unsafe { tpm::measure(bs, PCR_KERNEL_PARAMETERS, words(&n[..=len]), b"Profile") });
    }
    let mut image = None;
    for name in MEASURED {
        let auto = || this.sections(name).find(|d| machine.is_some() && dt::compatible(d) == machine);
        let Some(data) = (if name == b".dtbauto" { auto() } else { this.section(name) }) else { continue };
        let mut z = [0u8; 9];
        z[..name.len()].copy_from_slice(name);
        let ok = unsafe {
            tpm::measure(bs, PCR_KERNEL_IMAGE, &z[..=name.len()], name)
                && tpm::measure(bs, PCR_KERNEL_IMAGE, data, name)
        };
        image = Some(image.unwrap_or(true) && ok);
    }
    let len = args.given.len().max(args.extra().map(|t| t.len() + 1).sum());
    if let Ok(p) = unsafe { pages(bs, (len + 1) * 2) } {
        let w = unsafe { core::slice::from_raw_parts_mut(p as *mut u16, len + 1) };
        if !args.given.is_empty() {
            let n = crate::arguments(w, args.given, &[], core::iter::empty());
            add(unsafe { tpm::measure(bs, PCR_KERNEL_PARAMETERS, words(&w[..=n]), b"Load options") });
        }
        let n = crate::arguments(w, &[], &[], args.extra());
        if n > 0 {
            add(unsafe { tpm::measure(bs, PCR_KERNEL_PARAMETERS, words(&w[..=n]), b"Addon load options") });
        }
        unsafe { efi::free_pages(bs, p, (len + 1) * 2) };
    }
    (image == Some(true), params == Some(true))
}

/// What Linux's EFI stub measures when started from its PE entry and not from the handover, into PCR 9: the load
/// options, then the initrd, each an EV_EVENT_TAG event of its id and text (drivers/firmware/efi/libstub).
#[cfg(target_arch = "x86_64")]
pub unsafe fn linux(bs: &BootServices, kli: &LoadedImageProtocol, initrd: &[u8]) {
    const EV_EVENT_TAG: u32 = 6;
    let options = match kli.load_options.is_null() {
        true => &[][..],
        false => unsafe { core::slice::from_raw_parts(kli.load_options.cast::<u8>(), kli.load_options_size as usize) },
    };
    let events: [(u32, &[u8], &[u8]); 2] =
        [(0x8f3b_22ed, b"LOADED_IMAGE::LoadOptions\0", options), (0x8f3b_22ec, b"Linux initrd\0", initrd)];
    for (id, text, data) in events.into_iter().filter(|e| !e.2.is_empty()) {
        let mut e = [0u8; 64];
        e[..4].copy_from_slice(&id.to_le_bytes());
        e[4..8].copy_from_slice(&(text.len() as u32).to_le_bytes());
        e[8..8 + text.len()].copy_from_slice(text);
        unsafe { tpm::log(bs, 9, EV_EVENT_TAG, data, &e[..8 + text.len()]) };
    }
}
