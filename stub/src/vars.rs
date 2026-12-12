//! The boot loader interface's EFI variables, as systemd-stub sets them (and systemd-boot, where no loader did);
//! StubDevicePartMBR, psboot's own (under its vendor GUID), names an MBR partition as Linux's PARTUUID does, where
//! StubDevicePartUUID cannot.
use crate::Role;
use crate::addon::file_path;
use crate::devpath::Node;
use crate::efi::{self, le16, le32};
use crate::security::SHIM_LOCK;
use crate::text::{Path, Text};
use crate::time::Clock;
use crate::{devpath, tpm};
use core::ffi::c_void;
use core::ptr::null_mut;
use uefi_raw::protocol::device_path::{DeviceSubType, DeviceType};
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::BootServices;
use uefi_raw::table::runtime::{RuntimeServices, VariableAttributes};
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Guid, Status, guid};

pub const LOADER: Guid = guid!("4a67b082-0a4c-41cf-b6c7-440b29bb8c4f");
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
    unsafe { set_in(rt, &LOADER, name, value, always) }
}

/// [`set`], under `vendor`.
unsafe fn set_in<T>(rt: &RuntimeServices, vendor: &Guid, name: &[u16], value: &[T], always: bool) -> bool {
    unsafe {
        let (mut n, mut attr) = (0, VariableAttributes::empty());
        if always || (rt.get_variable)(name.as_ptr(), vendor, &mut attr, &mut n, null_mut()) == Status::NOT_FOUND {
            let attr = VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS;
            return (rt.set_variable)(name.as_ptr(), vendor, attr, size_of_val(value), value.as_ptr().cast())
                == Status::SUCCESS;
        }
        false
    }
}

/// Removes `name` (with its NUL), whatever its attributes, when it is there.
unsafe fn unset(rt: &RuntimeServices, name: &[u16]) {
    unsafe {
        let (mut n, mut attr) = (0, VariableAttributes::empty());
        if (rt.get_variable)(name.as_ptr(), &LOADER, &mut attr, &mut n, null_mut()) == Status::BUFFER_TOO_SMALL {
            let _ = (rt.set_variable)(name.as_ptr(), &LOADER, VariableAttributes::empty(), 0, null_mut());
        }
    }
}

/// Removes what psboot sets from Linux and systemd-boot for one boot only, when an earlier boot left it
/// non-volatile: in a boot without psboot it would be stale, and a loader cannot set its volatile one over it.
/// A volatile one a loader just set stays.
pub unsafe fn forget_earlier(st: &SystemTable, bs: &BootServices) {
    unsafe {
        let rt = &*st.runtime_services;
        unset_non_volatile(rt, bs, &b"LoaderEntries\0".map(u16::from));
        unset_non_volatile(rt, bs, &b"LoaderEntrySelected\0".map(u16::from));
        unset_non_volatile(rt, bs, &b"LoaderBootCountPath\0".map(u16::from));
    }
}

/// Removes `name` (with its NUL) when it is non-volatile, as a whole read of it reports.
unsafe fn unset_non_volatile(rt: &RuntimeServices, bs: &BootServices, name: &[u16]) {
    unsafe {
        let (mut n, mut attr) = (0, VariableAttributes::empty());
        if (rt.get_variable)(name.as_ptr(), &LOADER, &mut attr, &mut n, null_mut()) != Status::BUFFER_TOO_SMALL {
            return;
        }
        let len = n;
        let Ok(buf) = efi::pages(bs, len) else { return };
        let read = (rt.get_variable)(name.as_ptr(), &LOADER, &mut attr, &mut n, buf.cast());
        efi::free_pages(bs, buf, len);
        if read == Status::SUCCESS && attr.contains(VariableAttributes::NON_VOLATILE) {
            let _ = (rt.set_variable)(name.as_ptr(), &LOADER, VariableAttributes::empty(), 0, null_mut());
        }
    }
}

/// What LoaderTimeInitUSec was counted by, as the boot loader.
static mut CLOCK: Option<Clock> = None;

/// When psboot's kernel starts, as LoaderTimeInitUSec counts, under psboot's vendor GUID: psboot adds its own
/// time to it for LoaderTimeExecUSec.
pub unsafe fn starting(st: &SystemTable) {
    if let Some(c) = unsafe { CLOCK } {
        let at = *Text::new().num(c.usec(None), 1);
        unsafe { set_in(&*st.runtime_services, &efi::PSBOOT, &b"StubTimeExecUSec\0".map(u16::from), at.get(), true) };
    }
}

/// systemd's efivars.h. The loader's are psboot's, for LoaderFeatures when this stub is the boot loader; of the
/// stub's, credentials, extensions and the SMBIOS command line are psboot's (crates/psboot-core/src/extras.rs).
mod feature {
    pub const LOADER_CONFIG_TIMEOUT: u64 = 1 << 0;
    pub const LOADER_CONFIG_TIMEOUT_ONE_SHOT: u64 = 1 << 1;
    pub const LOADER_ENTRY_DEFAULT: u64 = 1 << 2;
    pub const LOADER_ENTRY_ONESHOT: u64 = 1 << 3;
    pub const LOADER_BOOT_COUNTING: u64 = 1 << 4;
    pub const LOADER_XBOOTLDR: u64 = 1 << 5;
    pub const LOADER_RANDOM_SEED: u64 = 1 << 6;
    pub const LOADER_LOAD_DRIVER: u64 = 1 << 7;
    pub const LOADER_SORT_KEY: u64 = 1 << 8;
    pub const LOADER_SAVED_ENTRY: u64 = 1 << 9;
    pub const LOADER_DEVICETREE: u64 = 1 << 10;
    pub const LOADER_SECUREBOOT_ENROLL: u64 = 1 << 11;
    pub const LOADER_RETAIN_SHIM: u64 = 1 << 12;
    pub const LOADER_MENU_DISABLE: u64 = 1 << 13;
    pub const LOADER_MULTI_PROFILE_UKI: u64 = 1 << 14;
    pub const LOADER_REPORT_URL: u64 = 1 << 15;
    pub const LOADER_TYPE1_UKI: u64 = 1 << 16;
    pub const LOADER_TYPE1_UKI_URL: u64 = 1 << 17;
    pub const LOADER_TPM2_ACTIVE_PCR_BANKS: u64 = 1 << 18;
    pub const LOADER_ENTRY_PREFERRED: u64 = 1 << 19;
    pub const LOADER_KEYBOARD_LAYOUT: u64 = 1 << 20;
    pub const LOADER_SMBIOS_MEASURED: u64 = 1 << 21;

    pub const STUB_REPORT_BOOT_PARTITION: u64 = 1 << 0;
    pub const STUB_PICK_UP_CREDENTIALS: u64 = 1 << 1;
    pub const STUB_PICK_UP_SYSEXTS: u64 = 1 << 2;
    pub const STUB_THREE_PCRS: u64 = 1 << 3;
    pub const STUB_RANDOM_SEED: u64 = 1 << 4;
    pub const STUB_CMDLINE_ADDONS: u64 = 1 << 5;
    pub const STUB_CMDLINE_SMBIOS: u64 = 1 << 6;
    pub const STUB_DEVICETREE_ADDONS: u64 = 1 << 7;
    pub const STUB_PICK_UP_CONFEXTS: u64 = 1 << 8;
    pub const STUB_MULTI_PROFILE_UKI: u64 = 1 << 9;
    pub const STUB_REPORT_STUB_PARTITION: u64 = 1 << 10;
    pub const STUB_REPORT_URL: u64 = 1 << 11;
    pub const STUB_SMBIOS_MEASURED: u64 = 1 << 12;
}

use feature::*;

const LOADER_FEATURES: u64 = LOADER_CONFIG_TIMEOUT
    | LOADER_CONFIG_TIMEOUT_ONE_SHOT
    | LOADER_ENTRY_DEFAULT
    | LOADER_ENTRY_ONESHOT
    | LOADER_BOOT_COUNTING
    | LOADER_XBOOTLDR
    | LOADER_RANDOM_SEED
    | LOADER_LOAD_DRIVER
    | LOADER_SORT_KEY
    | LOADER_SAVED_ENTRY
    // psboot installs a DeviceTree on arm64 only (crates/psboot-core/src/devicetree.rs).
    | if cfg!(target_arch = "aarch64") { LOADER_DEVICETREE } else { 0 }
    | LOADER_SECUREBOOT_ENROLL
    | LOADER_RETAIN_SHIM
    | LOADER_MENU_DISABLE
    | LOADER_MULTI_PROFILE_UKI
    | LOADER_REPORT_URL
    | LOADER_TYPE1_UKI
    | LOADER_TYPE1_UKI_URL
    | LOADER_TPM2_ACTIVE_PCR_BANKS
    | LOADER_ENTRY_PREFERRED
    | LOADER_KEYBOARD_LAYOUT
    | LOADER_SMBIOS_MEASURED;

const STUB_FEATURES: u64 = STUB_REPORT_BOOT_PARTITION
    | STUB_PICK_UP_CREDENTIALS
    | STUB_PICK_UP_SYSEXTS
    | STUB_THREE_PCRS
    | STUB_RANDOM_SEED
    | STUB_CMDLINE_ADDONS
    | STUB_CMDLINE_SMBIOS
    | STUB_DEVICETREE_ADDONS
    | STUB_PICK_UP_CONFEXTS
    | STUB_MULTI_PROFILE_UKI
    | STUB_REPORT_STUB_PARTITION
    | STUB_REPORT_URL
    | STUB_SMBIOS_MEASURED;

const ESRT: Guid = guid!("b122a263-3661-4f68-9929-78f8b0d62180");
/// EFI_SYSTEM_RESOURCE_TABLE's header, an entry, and in it FwType (1: the system's firmware) and
/// LastAttemptStatus (0: it went well).
const ESRT_HEADER: usize = 16;
const ESRT_ENTRY: usize = 40;
const ESRT_TYPE: usize = 16;
const ESRT_STATUS: usize = 36;

/// Whether the last update of the system's firmware failed, as systemd-boot reads it from the ESRT.
fn firmware_update_failed(st: &SystemTable) -> bool {
    let t = unsafe { core::slice::from_raw_parts(st.configuration_table, st.number_of_configuration_table_entries) };
    let Some(p) = t.iter().find(|t| t.vendor_guid == ESRT).map(|t| t.vendor_table as *const u8) else { return false };
    let count = le32(unsafe { core::slice::from_raw_parts(p, ESRT_HEADER) }, 0).unwrap_or(0) as usize;
    let entries = unsafe { core::slice::from_raw_parts(p.add(ESRT_HEADER), count.min(64) * ESRT_ENTRY) };
    let system = entries.chunks_exact(ESRT_ENTRY).find(|e| le32(e, ESRT_TYPE) == Some(1));
    system.is_some_and(|e| le32(e, ESRT_STATUS) != Some(0))
}

/// `psboot.dir=` for the partition of the image `li`, as the variables name it, for a Linux that cannot read
/// those: of printable ASCII without spaces, else none.
pub unsafe fn dir_option(bs: &BootServices, li: &LoadedImageProtocol) -> Option<&'static [u8]> {
    let (part, _) = unsafe { partition(bs, li) }?;
    let chars = b"psboot.dir=PARTUUID=".iter().map(|&b| b as u16).chain(part.chars().iter().copied());
    let len = chars.clone().count();
    if !chars.clone().all(|c| (0x21..0x7f).contains(&c)) {
        return None;
    }
    let b = unsafe { core::slice::from_raw_parts_mut(efi::pages(bs, len).ok()?, len) };
    b.iter_mut().zip(chars).for_each(|(b, c)| *b = c as u8);
    Some(b)
}

/// Sets them; whether this stub is the boot loader. `start`: the counter at its start.
pub unsafe fn export(
    st: &SystemTable,
    bs: &BootServices,
    li: &LoadedImageProtocol,
    profile: usize,
    start: u64,
) -> Role {
    unsafe {
        let rt = &*st.runtime_services;
        // bootc's composefs backend reads which boot loader it has here: psboot boots
        // what systemd-boot would, and without this bootc takes it for GRUB.
        let loader =
            set(rt, &b"LoaderInfo\0".map(u16::from), &b"psboot (systemd-boot compatible)\0".map(u16::from), false);
        if loader {
            set(rt, &b"LoaderFeatures\0".map(u16::from), &[LOADER_FEATURES], true);
            // systemd-boot's, at its start. LoaderTimeExecUSec is psboot's (crates/psboot/src/bli.rs): one there now
            // is an earlier boot's, from U-Boot's file.
            if let Some(c) = Clock::new(bs, start) {
                set(rt, &b"LoaderTimeInitUSec\0".map(u16::from), Text::new().num(c.usec(Some(start)), 1).get(), true);
                CLOCK = Some(c);
            }
            unset(rt, &b"LoaderTimeExecUSec\0".map(u16::from));
            // shim keeps its protocol for the addons when this image starts the kernel.
            if efi::locate::<c_void>(bs, &SHIM_LOCK).is_some() {
                let attr = VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS;
                let name = b"ShimRetainProtocol\0".map(u16::from);
                let _ = (rt.set_variable)(name.as_ptr(), &SHIM_LOCK, attr, 1, [1u8].as_ptr().cast());
            }
            // psboot measures what it boots (crates/psboot/src/measure.rs), when these can no longer be set.
            if tpm::find(bs).is_some() {
                measured(st, true, true, true);
            }
            // systemd-boot's text, as it spells it: psboot then starts on LoaderEntrySysFail.
            if firmware_update_failed(st) {
                set(rt, &b"LoaderSysFailReason\0".map(u16::from), &b"firmware-updare-failure\0".map(u16::from), true);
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
            set_in(rt, &efi::PSBOOT, &b"StubDevicePartMBR\0".map(u16::from), part, true);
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

/// The PCRs measured into, once they were.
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
