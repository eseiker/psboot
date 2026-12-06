//! The initrd, as Linux's EFI stub asks for it: LoadFile2 on a vendor media device path of its own.
use crate::efi::{ok, pages};
use core::ffi::c_void;
use core::ptr::{self, null, null_mut};
use uefi_raw::protocol::device_path::{DevicePathProtocol, DeviceSubType, DeviceType};
use uefi_raw::protocol::media::LoadFile2Protocol;
use uefi_raw::table::boot::{BootServices, InterfaceType};
use uefi_raw::{Boolean, Guid, Handle, Status, guid};

/// The device path the kernel's EFI stub asks LoadFile2 for its initrd on.
#[repr(C, packed)]
struct InitrdPath {
    ty: u8,
    sub: u8,
    len: [u8; 2],
    guid: Guid,
    end: [u8; 4],
}

static INITRD_PATH: InitrdPath = InitrdPath {
    ty: DeviceType::MEDIA.0,
    sub: DeviceSubType::MEDIA_VENDOR.0,
    len: [20, 0],
    guid: guid!("5568e427-68fc-4f3d-ac74-ca555231cc68"),
    end: [DeviceType::END.0, DeviceSubType::END_ENTIRE.0, 4, 0],
};

#[repr(C)]
struct Initrd {
    proto: LoadFile2Protocol,
    data: *const u8,
    len: usize,
}

static mut INITRD: Initrd = Initrd { proto: LoadFile2Protocol { load_file }, data: null(), len: 0 };

unsafe extern "efiapi" fn load_file(
    this: *mut LoadFile2Protocol,
    _: *const DevicePathProtocol,
    boot_policy: Boolean,
    size: *mut usize,
    buf: *mut c_void,
) -> Status {
    let me = this as *const Initrd;
    if boot_policy.0 != 0 {
        return Status::UNSUPPORTED;
    }
    unsafe {
        if buf.is_null() || *size < (*me).len {
            *size = (*me).len;
            return Status::BUFFER_TOO_SMALL;
        }
        ptr::copy_nonoverlapping((*me).data, buf as *mut u8, (*me).len);
        *size = (*me).len;
    }
    Status::SUCCESS
}

/// The initrd registered before this stub ran, taken off its device path.
pub unsafe fn previous(bs: &BootServices) -> Result<&'static [u8], Status> {
    unsafe {
        let mut dp = &INITRD_PATH as *const _ as *const DevicePathProtocol;
        let mut h: Handle = null_mut();
        if (bs.locate_device_path)(&LoadFile2Protocol::GUID, &mut dp, &mut h) != Status::SUCCESS {
            return Ok(&[]);
        }
        let mut lf: *mut c_void = null_mut();
        ok((bs.handle_protocol)(h, &LoadFile2Protocol::GUID, &mut lf))?;
        let lf = lf as *mut LoadFile2Protocol;
        let mut len = 0;
        match ((*lf).load_file)(lf, dp, Boolean(0), &mut len, null_mut()) {
            Status::BUFFER_TOO_SMALL => {}
            _ => return Ok(&[]),
        }
        let buf = pages(bs, len)?;
        ok(((*lf).load_file)(lf, dp, Boolean(0), &mut len, buf as *mut c_void))?;
        let mut path: *mut c_void = null_mut();
        ok((bs.handle_protocol)(h, &DevicePathProtocol::GUID, &mut path))?;
        ok((bs.uninstall_protocol_interface)(h, &DevicePathProtocol::GUID, path))?;
        Ok(core::slice::from_raw_parts(buf, len))
    }
}

/// `parts` one after the other in `buf`, each with zeros after it to a multiple of 4.
fn join(parts: &[&[u8]], buf: &mut [u8]) {
    let mut at = 0;
    for p in parts {
        let end = at + p.len().next_multiple_of(4);
        buf[at..at + p.len()].copy_from_slice(p);
        buf[at + p.len()..end].fill(0);
        at = end;
    }
}

/// `parts` as the initrd, when there is any, which with `offer` the kernel's EFI stub finds on LoadFile2.
pub unsafe fn install(bs: &BootServices, parts: &[&[u8]], offer: bool) -> Result<(), Status> {
    let len: usize = parts.iter().map(|p| p.len().next_multiple_of(4)).sum();
    if len == 0 {
        return Ok(());
    }
    let buf = unsafe { core::slice::from_raw_parts_mut(pages(bs, len)?, len) };
    join(parts, buf);
    let initrd = &raw mut INITRD;
    unsafe {
        (*initrd).data = buf.as_ptr();
        (*initrd).len = len;
    }
    if offer {
        let mut h: Handle = null_mut();
        let path = &INITRD_PATH as *const _ as *const c_void;
        ok(unsafe {
            (bs.install_protocol_interface)(&mut h, &DevicePathProtocol::GUID, InterfaceType::NATIVE_INTERFACE, path)
        })?;
        ok(unsafe {
            (bs.install_protocol_interface)(
                &mut h,
                &LoadFile2Protocol::GUID,
                InterfaceType::NATIVE_INTERFACE,
                initrd as *const c_void,
            )
        })?;
    }
    Ok(())
}

/// What [`install`] made, for the handover.
#[cfg(target_arch = "x86_64")]
pub fn get() -> &'static [u8] {
    let i = &raw const INITRD;
    unsafe { if (*i).len == 0 { &[] } else { core::slice::from_raw_parts((*i).data, (*i).len) } }
}
