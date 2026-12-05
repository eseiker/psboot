//! Where this image came from, as systemd-stub tells it in the boot loader interface's EFI variables:
//! StubDevicePartUUID and StubImageIdentifier, and the Loader pair and LoaderInfo where no loader set
//! them. psboot finds its own directory by them. A partition of an MBR disk, which those cannot name, is
//! in StubDevicePartMBR as Linux's PARTUUID has it. An image from memory, no partition on its device's
//! path, sets none.
use crate::addon::{PATH, Path, file_path};
use crate::rd;
use core::ffi::c_void;
use core::ptr::null_mut;
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::BootServices;
use uefi_raw::table::runtime::{RuntimeServices, VariableAttributes};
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
        let mut dp: *mut c_void = null_mut();
        if li.device_handle.is_null()
            || (bs.handle_protocol)(li.device_handle, &DevicePathProtocol::GUID, &mut dp) != Status::SUCCESS
        {
            return None;
        }
        let mut dp = dp as *const u8;
        // The hard drive node (media, 1): the partition's number at 4, its signature at 24, that one's kind at 41.
        while !(*dp == 4 && *dp.add(1) == 1 && rd::<u16>(dp.add(2)) >= 42) {
            let len = rd::<u16>(dp.add(2)) as usize;
            if *dp == 0x7f || len < 4 {
                return None;
            }
            dp = dp.add(len);
        }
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

/// Sets `name` (with its NUL) to `text` for this boot; unless `always`, only when it is not set.
unsafe fn set(rt: &RuntimeServices, name: &[u16], text: &[u16], always: bool) {
    unsafe {
        let (mut n, mut attr) = (0, VariableAttributes::empty());
        if always || (rt.get_variable)(name.as_ptr(), &LOADER, &mut attr, &mut n, null_mut()) == Status::NOT_FOUND {
            let attr = VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS;
            let _ = (rt.set_variable)(name.as_ptr(), &LOADER, attr, size_of_val(text), text.as_ptr().cast());
        }
    }
}

pub unsafe fn export(rt: &RuntimeServices, bs: &BootServices, li: &LoadedImageProtocol) {
    unsafe {
        // bootc's composefs backend reads which boot loader it has here: psboot boots
        // what systemd-boot would, and without this bootc takes it for GRUB.
        set(rt, &b"LoaderInfo\0".map(u16::from), &b"psboot (systemd-boot compatible)\0".map(u16::from), false);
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
