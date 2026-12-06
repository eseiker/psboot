//! Where this image came from, as systemd-stub tells it in the boot loader interface's EFI variables:
//! StubDevicePartUUID and StubImageIdentifier, and the Loader pair and LoaderInfo where no loader set
//! them. psboot finds its own directory by them. A partition of an MBR disk, which those cannot name, is
//! in StubDevicePartMBR as Linux's PARTUUID has it. An image from memory, no partition on its device's
//! path, sets none. Also as systemd-stub: StubInfo, StubFeatures and the firmware's LoaderFirmwareInfo
//! and LoaderFirmwareType; and LoaderFeatures, which psboot's are, when this stub is the loader.
use crate::Role;
use crate::addon::file_path;
use crate::devpath::Node;
use crate::efi::{self, le16, le32};
use crate::security::SHIM_LOCK;
use crate::text::{Path, Text};
use crate::{devpath, tpm};
use core::ffi::c_void;
use core::ptr::null_mut;
use uefi_raw::protocol::device_path::{DeviceSubType, DeviceType};
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::BootServices;
use uefi_raw::table::runtime::{RuntimeServices, VariableAttributes};
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Guid, Status, guid};

const LOADER: Guid = guid!("4a67b082-0a4c-41cf-b6c7-440b29bb8c4f");
const HII_DATABASE: Guid = guid!("ef9fc172-a1b2-4693-b327-6d32fc416042");
/// EFI_HII_KEYBOARD_LAYOUT's LayoutLength and LayoutDescriptorStringOffset, and its fixed part's size.
const LAYOUT_LENGTH: usize = 0;
const LAYOUT_DESCRIPTIONS: usize = 18;
const LAYOUT_HEADER: usize = 23;

#[repr(C)]
struct HiiDatabase {
    calls: [usize; 8],
    keyboard_layout: unsafe extern "efiapi" fn(*mut HiiDatabase, *const Guid, *mut u16, *mut u8) -> Status,
}

/// The firmware's keyboard layout, as the language tag of its first description (RFC 4646, "de-DE"), as
/// systemd-boot reports it. Many firmwares have none (U-Boot's HII database has no keyboard layouts).
unsafe fn keyboard_layout(bs: &BootServices) -> Option<Text> {
    unsafe {
        let db = efi::locate::<HiiDatabase>(bs, &HII_DATABASE)?;
        let mut len = 0u16;
        let s = ((*db).keyboard_layout)(db, null_mut(), &mut len, null_mut());
        if s != Status::BUFFER_TOO_SMALL || (len as usize) < LAYOUT_HEADER {
            return None;
        }
        let buf = crate::efi::pages(bs, len as usize).ok()?;
        let mut got = len;
        if ((*db).keyboard_layout)(db, null_mut(), &mut got, buf) != Status::SUCCESS || got != len {
            return None;
        }
        // At the descriptions: a count, then UCS-2 "<language> <description>".
        let b = core::slice::from_raw_parts(buf, len as usize);
        let off = le32(b, LAYOUT_DESCRIPTIONS)? as usize;
        if le16(b, LAYOUT_LENGTH)? != len || le16(b, off)? == 0 {
            return None;
        }
        let mut t = Text::new();
        for i in 0.. {
            match le16(b, off + 2 + 2 * i)? {
                0x20 if i > 0 => return Some(t),
                0 | 0x20 => return None,
                c => _ = t.push(c),
            }
        }
        None
    }
}

/// The partition on the device's path, as text: a GPT one's GUID, or (true) an MBR one's disk signature and
/// number as Linux's PARTUUID has it.
unsafe fn partition(bs: &BootServices, li: &LoadedImageProtocol) -> Option<(Text, bool)> {
    let hd = devpath::hard_drive(unsafe { node(bs, li, DeviceType::MEDIA, DeviceSubType::MEDIA_HARD_DRIVE) }?)?;
    let (n, g) = (hd.partition_number, hd.partition_signature);
    let be = |r: core::ops::Range<usize>| g[r].iter().fold(0, |v, &b| v << 8 | b as u64);
    let le = |r: core::ops::Range<usize>| g[r].iter().rev().fold(0, |v, &b| v << 8 | b as u64);
    let mut t = Text::new();
    match hd.signature_type {
        devpath::SIGNATURE_GUID => {
            let dash = b'-' as u16;
            t.hex(le(0..4), 8).push(dash).hex(le(4..6), 4).push(dash).hex(le(6..8), 4).push(dash);
            t.hex(be(8..10), 4).push(dash).hex(be(10..16), 12);
            Some((t, false))
        }
        devpath::SIGNATURE_MBR if le(0..4) != 0 && n < 256 => {
            Some((*t.hex(le(0..4), 8).push(b'-' as u16).hex(n as u64, 2), true))
        }
        _ => None,
    }
}

/// The first node of `ty` and `sub` on the path of the device the image came from.
unsafe fn node<'a>(
    bs: &BootServices,
    li: &LoadedImageProtocol,
    ty: DeviceType,
    sub: DeviceSubType,
) -> Option<Node<'a>> {
    if li.device_handle.is_null() {
        return None;
    }
    devpath::nodes(unsafe { efi::device_path(bs, li.device_handle) }?).find(|n| n.is(ty, sub))
}

/// The URL it was loaded from over HTTP: the URI node, as UCS-2 with its NUL in `out`. None when there is none, or
/// it does not fit.
unsafe fn url<'a>(bs: &BootServices, li: &LoadedImageProtocol, out: &'a mut [u16; 1024]) -> Option<&'a [u16]> {
    let uri = unsafe { node(bs, li, DeviceType::MESSAGING, DeviceSubType::MESSAGING_URI) }?.data;
    if uri.is_empty() || uri.len() >= out.len() {
        return None;
    }
    for (o, &c) in out.iter_mut().zip(uri) {
        *o = c as u16;
    }
    out[uri.len()] = 0;
    Some(&out[..=uri.len()])
}

/// Sets `name` (with its NUL) to `value` for this boot; unless `always`, only when it is not set. Whether
/// it did.
unsafe fn set<T>(rt: &RuntimeServices, name: &[u16], value: &[T], always: bool) -> bool {
    unsafe {
        let (mut n, mut attr) = (0, VariableAttributes::empty());
        if always || (rt.get_variable)(name.as_ptr(), &LOADER, &mut attr, &mut n, null_mut()) == Status::NOT_FOUND {
            let attr = VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS;
            return (rt.set_variable)(name.as_ptr(), &LOADER, attr, size_of_val(value), value.as_ptr().cast())
                == Status::SUCCESS;
        }
        false
    }
}

/// systemd-boot's features (efivars.h) that psboot has: the variables bootctl and systemctl set for the next
/// boot and loader.conf's (crates/psboot/src/bli.rs), XBOOTLDR, sort-key, a timeout of menu-disabled, UKI profiles
/// and Type #1's uki.
const LOADER_FEATURES: u64 = 1 << 0 // LoaderConfigTimeout
    | 1 << 1 // LoaderConfigTimeoutOneShot
    | 1 << 2 // LoaderEntryDefault
    | 1 << 3 // LoaderEntryOneShot
    | 1 << 4 // boot counting
    | 1 << 5 // XBOOTLDR
    | 1 << 6 // random seed
    | 1 << 7 // drop-in drivers (drivers.rs)
    | 1 << 8 // sort-key
    | 1 << 9 // @saved
    | (cfg!(target_arch = "aarch64") as u64) << 10 // devicetree (arm64: crates/psboot-core/src/devicetree.rs)
    | 1 << 11 // Secure Boot keys from loader/keys (crates/psboot/src/firmware.rs)
    | 1 << 12 // ShimRetainProtocol
    | 1 << 13 // menu-disabled
    | 1 << 14 // multi-profile UKIs
    | 1 << 15 // LoaderDeviceURL
    | 1 << 16 // uki
    | 1 << 17 // uki-url
    | 1 << 18 // LoaderTpm2ActivePcrBanks
    | 1 << 20 // LoaderKeyboardLayout
    | 1 << 21; // SMBIOS into PCR 1 (crates/psboot/src/measure.rs)

/// systemd-stub's (efivars.h) that this stub has: LoaderDevicePartUUID, .cmdline and .dtb addons, and
/// StubDevicePartUUID with StubImageIdentifier; and that psboot has for the UKIs it boots (crates/psboot-core/
/// src/extras.rs): credentials, system and configuration extensions beside them, the SMBIOS command line.
const STUB_FEATURES: u64 = 1 << 0 // LoaderDevicePartUUID
    | 1 << 1 // credentials
    | 1 << 2 // sysexts
    | 1 << 3 // PCRs 11, 12 and 13
    | 1 << 4 // random seed
    | 1 << 5 // .cmdline addons
    | 1 << 6 // SMBIOS command line
    | 1 << 7 // .dtb addons
    | 1 << 8 // confexts
    | 1 << 9 // "@<n>" chooses a profile
    | 1 << 10 // StubDevicePartUUID
    | 1 << 11 // StubDeviceURL
    | 1 << 12; // SMBIOS into PCR 1

/// Sets them; whether this stub is the boot loader.
pub unsafe fn export(st: &SystemTable, bs: &BootServices, li: &LoadedImageProtocol, profile: usize) -> Role {
    unsafe {
        let rt = &*st.runtime_services;
        // bootc's composefs backend reads which boot loader it has here: psboot boots
        // what systemd-boot would, and without this bootc takes it for GRUB.
        let loader =
            set(rt, &b"LoaderInfo\0".map(u16::from), &b"psboot (systemd-boot compatible)\0".map(u16::from), false);
        if loader {
            set(rt, &b"LoaderFeatures\0".map(u16::from), &[LOADER_FEATURES], true);
            // As systemd-boot: shim keeps its protocol when this image starts the kernel, for the addons.
            if efi::locate::<c_void>(bs, &SHIM_LOCK).is_some() {
                let attr = VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS;
                let name = b"ShimRetainProtocol\0".map(u16::from);
                let _ = (rt.set_variable)(name.as_ptr(), &SHIM_LOCK, attr, 1, [1u8].as_ptr().cast());
            }
            // psboot measures what it boots as systemd-boot and systemd-stub do (crates/psboot/src/measure.rs),
            // in Linux, when these can no longer be set.
            if tpm::find(bs).is_some() {
                measured(st, true, true, true);
            }
        }
        let banks = *Text::new().ascii(b"0x").hex(tpm::active_banks(bs) as u64, 8);
        set(rt, &b"LoaderTpm2ActivePcrBanks\0".map(u16::from), banks.get(), false);
        if let Some(lang) = keyboard_layout(bs) {
            set(rt, &b"LoaderKeyboardLayout\0".map(u16::from), lang.get(), false);
        }
        let mut buf = [0; 1024];
        if let Some(u) = url(bs, li, &mut buf) {
            set(rt, &b"StubDeviceURL\0".map(u16::from), u, true);
            if loader {
                set(rt, &b"LoaderDeviceURL\0".map(u16::from), u, true);
            }
        }
        let stub = *Text::new().ascii(b"psboot-stub ").ascii(env!("CARGO_PKG_VERSION").as_bytes());
        set(rt, &b"StubInfo\0".map(u16::from), stub.get(), true);
        set(rt, &b"StubFeatures\0".map(u16::from), &[STUB_FEATURES], true);
        set(rt, &b"StubProfile\0".map(u16::from), Text::new().num(profile as u64, 1).get(), true);
        let info = *Text::new().ucs2(st.firmware_vendor).push(b' ' as u16).version(st.firmware_revision);
        set(rt, &b"LoaderFirmwareInfo\0".map(u16::from), info.get(), false);
        let kind = *Text::new().ascii(b"UEFI ").version(st.header.revision.0);
        set(rt, &b"LoaderFirmwareType\0".map(u16::from), kind.get(), false);
        let role = if loader { Role::Loader } else { Role::Stub };
        let Some((part, mbr)) = partition(bs, li) else { return role };
        let part = part.get();
        let mut image = Path::new();
        let image = file_path(li.file_path, &mut image).then(|| image.get());
        if mbr {
            set(rt, &b"StubDevicePartMBR\0".map(u16::from), part, true);
        } else {
            set(rt, &b"StubDevicePartUUID\0".map(u16::from), part, true);
            set(rt, &b"LoaderDevicePartUUID\0".map(u16::from), part, false);
        }
        if let Some(image) = image {
            set(rt, &b"StubImageIdentifier\0".map(u16::from), image, true);
            set(rt, &b"LoaderImageIdentifier\0".map(u16::from), image, false);
        }
        role
    }
}

/// The PCRs measured into, as systemd-stub (and its boot loader, for SMBIOS) tell them once they did.
pub unsafe fn measured(st: &SystemTable, image: bool, params: bool, smbios: bool) {
    unsafe {
        let rt = &*st.runtime_services;
        let pcr = |n: u32| *Text::new().num(n as u64, 1);
        if image {
            set(rt, &b"StubPcrKernelImage\0".map(u16::from), pcr(tpm::PCR_KERNEL_IMAGE).get(), true);
        }
        if params {
            set(rt, &b"StubPcrKernelParameters\0".map(u16::from), pcr(tpm::PCR_KERNEL_PARAMETERS).get(), true);
        }
        if smbios {
            set(rt, &b"LoaderPcrSMBIOS\0".map(u16::from), pcr(tpm::PCR_SMBIOS).get(), true);
        }
    }
}
