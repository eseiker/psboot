//! Where this image came from, as systemd-stub tells it in the boot loader interface's EFI variables:
//! StubDevicePartUUID and StubImageIdentifier, and the Loader pair and LoaderInfo where no loader set
//! them. psboot finds its own directory by them. A partition of an MBR disk, which those cannot name, is
//! in StubDevicePartMBR as Linux's PARTUUID has it. An image from memory, no partition on its device's
//! path, sets none. Also as systemd-stub: StubInfo, StubFeatures and the firmware's LoaderFirmwareInfo
//! and LoaderFirmwareType; and LoaderFeatures, which psboot's are, when this stub is the loader.
use crate::addon::{PATH, Path, file_path};
use crate::{rd, tpm};
use core::ffi::c_void;
use core::ptr::null_mut;
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::BootServices;
use uefi_raw::table::runtime::{RuntimeServices, VariableAttributes};
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Guid, Status, guid};

const LOADER: Guid = guid!("4a67b082-0a4c-41cf-b6c7-440b29bb8c4f");
const SHIM_LOCK: Guid = guid!("605dab50-e046-4300-abb6-3dd810dd8b23");
const HII_DATABASE: Guid = guid!("ef9fc172-a1b2-4693-b327-6d32fc416042");

#[repr(C)]
struct HiiDatabase {
    calls: [usize; 8],
    keyboard_layout: unsafe extern "efiapi" fn(*mut HiiDatabase, *const Guid, *mut u16, *mut u8) -> Status,
}

/// The firmware's keyboard layout, as the language tag of its first description (RFC 4646, "de-DE"), as
/// systemd-boot reports it. Many firmwares have none (U-Boot's HII database has no keyboard layouts).
unsafe fn keyboard_layout(bs: &BootServices) -> Option<Text> {
    unsafe {
        let mut p: *mut c_void = null_mut();
        if (bs.locate_protocol)(&HII_DATABASE, null_mut(), &mut p) != Status::SUCCESS {
            return None;
        }
        let db = p as *mut HiiDatabase;
        let mut len = 0u16;
        if ((*db).keyboard_layout)(db, null_mut(), &mut len, null_mut()) != Status::BUFFER_TOO_SMALL || len < 23 {
            return None;
        }
        let buf = crate::pages(bs, len as usize).ok()?;
        let mut got = len;
        if ((*db).keyboard_layout)(db, null_mut(), &mut got, buf) != Status::SUCCESS || got != len {
            return None;
        }
        // EFI_HII_KEYBOARD_LAYOUT: its length at 0, the offset of its descriptions at 18; there, a count and
        // UCS-2 "<language> <description>".
        let b = core::slice::from_raw_parts(buf, len as usize);
        let off = crate::le(b, 18, 4)?;
        if crate::le(b, 0, 2)? != len as usize || crate::le(b, off, 2)? == 0 {
            return None;
        }
        let mut t = Text::new();
        for i in 0.. {
            match crate::le(b, off + 2 + 2 * i, 2)? as u16 {
                0x20 if i > 0 => return Some(t),
                0 | 0x20 => return None,
                c => _ = t.push(c),
            }
        }
        None
    }
}

/// `bytes` in hex, a `-` before the ones at `dashes`, and a NUL.
fn hex(bytes: &[u8], dashes: &[usize]) -> [u16; 37] {
    let mut text = [0; 37];
    let mut n = 0;
    for (i, b) in bytes.iter().enumerate() {
        if dashes.contains(&i) {
            text[n] = b'-' as u16;
            n += 1;
        }
        for h in [b >> 4, b & 15] {
            text[n] = b"0123456789abcdef"[h as usize] as u16;
            n += 1;
        }
    }
    text
}

/// The partition on the device's path, as text: a GPT one's GUID, or (true) an MBR one's disk signature and
/// number.
unsafe fn partition(bs: &BootServices, li: &LoadedImageProtocol) -> Option<([u16; 37], bool)> {
    unsafe {
        // The hard drive node (media, 1): the partition's number at 4, its signature at 24, that one's kind at 41.
        let dp = node(bs, li, 4, 1, 42)?;
        let (n, g): (u32, [u8; 16]) = (rd(dp.add(4)), rd(dp.add(24)));
        match *dp.add(41) {
            2 => Some((
                hex(&[3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15].map(|i| g[i]), &[4, 6, 8, 10]),
                false,
            )),
            1 if g[..4] != [0; 4] && n < 256 => Some((hex(&[g[3], g[2], g[1], g[0], n as u8], &[4]), true)),
            _ => None,
        }
    }
}

/// The first node of `kind` and `sub`, `min` bytes long at least, on the path of the device the image came from.
unsafe fn node(bs: &BootServices, li: &LoadedImageProtocol, kind: u8, sub: u8, min: u16) -> Option<*const u8> {
    unsafe {
        let mut dp: *mut c_void = null_mut();
        if li.device_handle.is_null()
            || (bs.handle_protocol)(li.device_handle, &DevicePathProtocol::GUID, &mut dp) != Status::SUCCESS
        {
            return None;
        }
        let mut dp = dp as *const u8;
        while !(*dp == kind && *dp.add(1) == sub && rd::<u16>(dp.add(2)) >= min) {
            let len = rd::<u16>(dp.add(2)) as usize;
            if *dp == 0x7f || len < 4 {
                return None;
            }
            dp = dp.add(len);
        }
        Some(dp)
    }
}

/// The URL it was loaded from over HTTP: the URI node (messaging, 24), as UCS-2 with its NUL in `out`. None
/// when there is none, or it does not fit.
unsafe fn url<'a>(bs: &BootServices, li: &LoadedImageProtocol, out: &'a mut [u16; 1024]) -> Option<&'a [u16]> {
    unsafe {
        let dp = node(bs, li, 3, 24, 5)?;
        let len = rd::<u16>(dp.add(2)) as usize - 4;
        if len >= out.len() {
            return None;
        }
        for (i, o) in out.iter_mut().take(len).enumerate() {
            *o = *dp.add(4 + i) as u16;
        }
        out[len] = 0;
        Some(&out[..=len])
    }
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

/// UCS-2 text with its NUL, made a piece at a time.
#[derive(Clone, Copy)]
struct Text {
    c: [u16; 128],
    n: usize,
}

impl Text {
    fn new() -> Self {
        Text { c: [0; 128], n: 0 }
    }
    fn push(&mut self, c: u16) -> &mut Self {
        if self.n < self.c.len() - 1 {
            self.c[self.n] = c;
            self.n += 1;
        }
        self
    }
    fn ascii(&mut self, s: &[u8]) -> &mut Self {
        s.iter().for_each(|&c| _ = self.push(c as u16));
        self
    }
    /// Up to its NUL.
    unsafe fn ucs2(&mut self, s: *const u16) -> &mut Self {
        let mut p = s;
        while !p.is_null() && unsafe { *p } != 0 && self.n < self.c.len() - 1 {
            self.push(unsafe { *p });
            p = unsafe { p.add(1) };
        }
        self
    }
    /// `v` in decimal, at least `width` digits.
    fn num(&mut self, v: u32, width: usize) -> &mut Self {
        let mut d = [0u8; 10];
        let (mut v, mut i) = (v, 0);
        while v > 0 || i < width.max(1) {
            d[i] = b'0' + (v % 10) as u8;
            (v, i) = (v / 10, i + 1);
        }
        d[..i].iter().rev().for_each(|&c| _ = self.push(c as u16));
        self
    }
    /// `v` in hex, 8 digits.
    fn hex(&mut self, v: u32) -> &mut Self {
        (0..8).rev().for_each(|i| _ = self.push(b"0123456789abcdef"[(v >> (4 * i)) as usize & 15] as u16));
        self
    }
    /// A version as UEFI packs one: major in the high half, minor in the low one.
    fn version(&mut self, v: u32) -> &mut Self {
        self.num(v >> 16, 1).push(b'.' as u16).num(v & 0xffff, 2)
    }
    fn get(&self) -> &[u16] {
        &self.c[..=self.n]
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

/// Sets them; whether this stub is the boot loader (no other set LoaderInfo).
pub unsafe fn export(st: &SystemTable, bs: &BootServices, li: &LoadedImageProtocol, profile: usize) -> bool {
    unsafe {
        let rt = &*st.runtime_services;
        // bootc's composefs backend reads which boot loader it has here: psboot boots
        // what systemd-boot would, and without this bootc takes it for GRUB.
        let loader =
            set(rt, &b"LoaderInfo\0".map(u16::from), &b"psboot (systemd-boot compatible)\0".map(u16::from), false);
        if loader {
            set(rt, &b"LoaderFeatures\0".map(u16::from), &[LOADER_FEATURES], true);
            // As systemd-boot: shim keeps its protocol when this image starts the kernel, for the addons.
            let mut shim: *mut c_void = null_mut();
            if (bs.locate_protocol)(&SHIM_LOCK, null_mut(), &mut shim) == Status::SUCCESS {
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
        let banks = *Text::new().ascii(b"0x").hex(tpm::active_banks(bs));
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
        set(rt, &b"StubProfile\0".map(u16::from), Text::new().num(profile as u32, 1).get(), true);
        let info = *Text::new().ucs2(st.firmware_vendor).push(b' ' as u16).version(st.firmware_revision);
        set(rt, &b"LoaderFirmwareInfo\0".map(u16::from), info.get(), false);
        let kind = *Text::new().ascii(b"UEFI ").version(st.header.revision.0);
        set(rt, &b"LoaderFirmwareType\0".map(u16::from), kind.get(), false);
        let Some((part, mbr)) = partition(bs, li) else { return loader };
        let part = &part[..=part.iter().position(|&c| c == 0).unwrap_or(36)];
        let mut image = Path { c: [0; PATH], n: 0 };
        let image = file_path(li.file_path as *const u8, &mut image).then(|| &image.c[..=image.n]);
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
        loader
    }
}

/// The PCRs measured into, as systemd-stub (and its boot loader, for SMBIOS) tell them once they did.
pub unsafe fn measured(st: &SystemTable, image: bool, params: bool, smbios: bool) {
    unsafe {
        let rt = &*st.runtime_services;
        let pcr = |n| *Text::new().num(n, 1);
        if image {
            set(rt, &b"StubPcrKernelImage\0".map(u16::from), pcr(11).get(), true);
        }
        if params {
            set(rt, &b"StubPcrKernelParameters\0".map(u16::from), pcr(12).get(), true);
        }
        if smbios {
            set(rt, &b"LoaderPcrSMBIOS\0".map(u16::from), pcr(1).get(), true);
        }
    }
}
