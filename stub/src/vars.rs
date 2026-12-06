//! Where this image came from, as systemd-stub tells it in the boot loader interface's EFI variables:
//! StubDevicePartUUID and StubImageIdentifier, and the Loader pair and LoaderInfo where no loader set
//! them. psboot finds its own directory by them. A partition of an MBR disk, which those cannot name, is
//! in StubDevicePartMBR as Linux's PARTUUID has it. An image from memory, no partition on its device's
//! path, sets none. Also as systemd-stub: StubInfo, StubFeatures and the firmware's LoaderFirmwareInfo
//! and LoaderFirmwareType; and LoaderFeatures, which psboot's are, when this stub is the loader.
use crate::addon::{PATH, Path, file_path};
use crate::rd;
use core::ffi::c_void;
use core::ptr::null_mut;
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::BootServices;
use uefi_raw::table::runtime::{RuntimeServices, VariableAttributes};
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Guid, Status, guid};

const LOADER: Guid = guid!("4a67b082-0a4c-41cf-b6c7-440b29bb8c4f");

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
    | 1 << 8 // sort-key
    | 1 << 9 // @saved
    | 1 << 13 // menu-disabled
    | 1 << 14 // multi-profile UKIs
    | 1 << 15 // LoaderDeviceURL
    | 1 << 16; // uki

/// systemd-stub's (efivars.h) that this stub has: LoaderDevicePartUUID, .cmdline and .dtb addons, and
/// StubDevicePartUUID with StubImageIdentifier; and that psboot has for the UKIs it boots (crates/psboot-core/
/// src/extras.rs): credentials, system and configuration extensions beside them, the SMBIOS command line.
const STUB_FEATURES: u64 = 1 << 0 // LoaderDevicePartUUID
    | 1 << 1 // credentials
    | 1 << 2 // sysexts
    | 1 << 4 // random seed
    | 1 << 5 // .cmdline addons
    | 1 << 6 // SMBIOS command line
    | 1 << 7 // .dtb addons
    | 1 << 8 // confexts
    | 1 << 10 // StubDevicePartUUID
    | 1 << 11; // StubDeviceURL

pub unsafe fn export(st: &SystemTable, bs: &BootServices, li: &LoadedImageProtocol) {
    unsafe {
        let rt = &*st.runtime_services;
        // bootc's composefs backend reads which boot loader it has here: psboot boots
        // what systemd-boot would, and without this bootc takes it for GRUB.
        let loader =
            set(rt, &b"LoaderInfo\0".map(u16::from), &b"psboot (systemd-boot compatible)\0".map(u16::from), false);
        if loader {
            set(rt, &b"LoaderFeatures\0".map(u16::from), &[LOADER_FEATURES], true);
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
        let info = *Text::new().ucs2(st.firmware_vendor).push(b' ' as u16).version(st.firmware_revision);
        set(rt, &b"LoaderFirmwareInfo\0".map(u16::from), info.get(), false);
        let kind = *Text::new().ascii(b"UEFI ").version(st.header.revision.0);
        set(rt, &b"LoaderFirmwareType\0".map(u16::from), kind.get(), false);
        let Some((part, mbr)) = partition(bs, li) else { return };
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
    }
}
