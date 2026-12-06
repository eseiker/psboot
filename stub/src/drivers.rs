//! systemd-boot's drop-in drivers: the EFI drivers in \EFI\systemd\drivers\ named *<arch>.efi, started in name
//! order before anything else is read, then every controller connected again so that they take effect. Only
//! when this stub is the boot loader: one that started it has done this already.
use crate::addon::{self, PATH, Path, ascii, ends};
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::{BootServices, MemoryType};
use uefi_raw::{Boolean, Handle, Status};

#[cfg(target_arch = "x86_64")]
const END: &[u8] = b"x64.efi";
#[cfg(target_arch = "aarch64")]
const END: &[u8] = b"aa64.efi";
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const END: &[u8] = b"\0";

pub unsafe fn load(bs: &BootServices, image: Handle, li: &LoadedImageProtocol, sb: bool) {
    unsafe {
        let Some(root) = addon::root(bs, li) else { return };
        let mut dir = Path { c: [0; PATH], n: 0 };
        dir.push(ascii("\\EFI\\systemd\\drivers"));
        let mut started = 0;
        for p in addon::list(bs, root, &dir, |n| ends(n, END)).iter() {
            let Some(h) = addon::one(bs, image, li.device_handle, root, p, sb) else { continue };
            let mut dli: *mut c_void = null_mut();
            let driver = (bs.handle_protocol)(h, &LoadedImageProtocol::GUID, &mut dli) == Status::SUCCESS
                && matches!(
                    (*(dli as *const LoadedImageProtocol)).image_code_type,
                    MemoryType::BOOT_SERVICES_CODE | MemoryType::RUNTIME_SERVICES_CODE
                );
            // A driver that only sets something up returns ABORTED to be unloaded.
            match driver.then(|| (bs.start_image)(h, null_mut(), null_mut())) {
                Some(Status::SUCCESS) => started += 1,
                Some(Status::ABORTED) => {}
                _ => _ = (bs.unload_image)(h),
            }
        }
        let _ = ((*root).close)(root);
        if started > 0 {
            connect_all(bs);
        }
    }
}

unsafe fn connect_all(bs: &BootServices) {
    unsafe {
        let (mut n, mut handles): (usize, *mut Handle) = (0, null_mut());
        // AllHandles: 0.
        if (bs.locate_handle_buffer)(0, null(), null(), &mut n, &mut handles) != Status::SUCCESS {
            return;
        }
        for i in 0..n {
            let _ = (bs.connect_controller)(*handles.add(i), null_mut(), null(), Boolean(1));
        }
        let _ = (bs.free_pool)(handles as *mut u8);
    }
}
