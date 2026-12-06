//! x86: the kernel's 64-bit EFI handover entry, through which psboot boots it with its initrd in boot_params.
//! Started from its PE entry, the kernel's EFI stub would load the initrd from LoadFile2 and describe it in an
//! INITRD config table, which outlives it, and which kernels kexec'd later read and wipe, over whatever is there by
//! then.
use crate::pages;
use core::ptr;
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::BootServices;
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Handle, Status};

/// struct boot_params and its setup_header (arch/x86/include/uapi/asm/bootparam.h).
mod bp {
    pub const SIZE: usize = 4096;
    pub const EXT_RAMDISK_IMAGE: usize = 0x0c0;
    pub const EXT_RAMDISK_SIZE: usize = 0x0c4;
    pub const EXT_CMD_LINE_PTR: usize = 0x0c8;
    /// The setup header starts here.
    pub const SETUP_SECTS: usize = 0x1f1;
    /// Its second byte is how far the header goes past HEADER.
    pub const JUMP: usize = 0x200;
    pub const HEADER: usize = 0x202;
    pub const VERSION: usize = 0x206;
    pub const TYPE_OF_LOADER: usize = 0x210;
    pub const RAMDISK_IMAGE: usize = 0x218;
    pub const RAMDISK_SIZE: usize = 0x21c;
    pub const CMD_LINE_PTR: usize = 0x228;
    pub const XLOADFLAGS: usize = 0x236;
    pub const HANDOVER_OFFSET: usize = 0x264;
    /// The most the setup header takes.
    pub const HDR_END: usize = 0x290;

    pub const MAGIC: &[u8; 4] = b"HdrS";
    /// 2.11, which has handover_offset.
    pub const VERSION_HANDOVER: u16 = 0x20b;
    pub const XLF_EFI_HANDOVER_64: u16 = 1 << 3;
    /// The 64-bit entry is this far past the 32-bit one, at handover_offset.
    pub const HANDOVER_64: usize = 0x200;
    pub const LOADER_UNDEFINED: u8 = 0xff;
}

/// Where the kernel's 64-bit EFI handover entry is from its image's start.
pub fn entry(linux: &[u8]) -> Option<usize> {
    let u16_at = |o: usize| linux.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| linux.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let ok = linux.get(bp::HEADER..bp::HEADER + 4) == Some(bp::MAGIC)
        && u16_at(bp::VERSION)? >= bp::VERSION_HANDOVER
        && u16_at(bp::XLOADFLAGS)? & bp::XLF_EFI_HANDOVER_64 != 0;
    let off = u32_at(bp::HANDOVER_OFFSET).filter(|&o| ok && o != 0)?;
    Some((*linux.get(bp::SETUP_SECTS)? as usize + 1) * 512 + off as usize + bp::HANDOVER_64)
}

/// Starts the kernel at `entry` with boot_params: its setup header, the command line, `initrd`.
pub unsafe fn boot(
    bs: &BootServices,
    kernel: Handle,
    st: *const SystemTable,
    kli: &LoadedImageProtocol,
    linux: &[u8],
    entry: usize,
    initrd: &[u8],
) -> Result<Status, Status> {
    unsafe {
        let p = pages(bs, bp::SIZE)?;
        ptr::write_bytes(p, 0, bp::SIZE);
        let end = (bp::HEADER + linux[bp::JUMP + 1] as usize).min(bp::HDR_END);
        ptr::copy_nonoverlapping(linux.as_ptr().add(bp::SETUP_SECTS), p.add(bp::SETUP_SECTS), end - bp::SETUP_SECTS);
        *p.add(bp::TYPE_OF_LOADER) = bp::LOADER_UNDEFINED;
        let set = |lo: usize, hi: usize, v: u64| {
            ptr::write_unaligned(p.add(lo) as *mut u32, v as u32);
            ptr::write_unaligned(p.add(hi) as *mut u32, (v >> 32) as u32);
        };
        // The load options, as ASCII.
        let w = match kli.load_options.is_null() {
            true => &[][..],
            false => core::slice::from_raw_parts(kli.load_options as *const u16, kli.load_options_size as usize / 2),
        };
        let cmdline = pages(bs, w.len() + 1)?;
        let mut at = 0;
        for &c in w.iter().take_while(|&&c| c != 0) {
            *cmdline.add(at) = if c < 0x80 { c as u8 } else { b'?' };
            at += 1;
        }
        *cmdline.add(at) = 0;
        set(bp::CMD_LINE_PTR, bp::EXT_CMD_LINE_PTR, cmdline as u64);
        if !initrd.is_empty() {
            set(bp::RAMDISK_IMAGE, bp::EXT_RAMDISK_IMAGE, initrd.as_ptr() as u64);
            set(bp::RAMDISK_SIZE, bp::EXT_RAMDISK_SIZE, initrd.len() as u64);
        }
        let f: unsafe extern "sysv64" fn(Handle, *const SystemTable, *mut u8) =
            core::mem::transmute(kli.image_base as usize + entry);
        f(kernel, st, p);
        Err(Status::LOAD_ERROR)
    }
}
