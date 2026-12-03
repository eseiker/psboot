//! DeviceTrees from .dtb and .dtbauto sections, installed as systemd-stub does.
use crate::pages_of;
use core::ffi::c_void;
use core::ptr::{self, null_mut};
use uefi_raw::table::boot::{BootServices, MemoryType};
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Guid, Status, guid};

const DT: Guid = guid!("b1b621d5-f19c-41a5-830b-d9152c69aae0");
const FIXUP: Guid = guid!("e617d64c-fe08-46da-f4dc-bbd5870c7300");

#[repr(C)]
struct Fixup {
    revision: u64,
    fixup: unsafe extern "efiapi" fn(*mut Fixup, *mut c_void, *mut usize, u32) -> Status,
}

fn be32(d: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_be_bytes(d.get(i..i + 4)?.try_into().ok()?) as usize)
}

/// The firmware's DeviceTree.
pub fn firmware(st: &SystemTable) -> Option<&'static [u8]> {
    let t = unsafe { core::slice::from_raw_parts(st.configuration_table, st.number_of_configuration_table_entries) };
    let p = t.iter().find(|t| t.vendor_guid == DT)?.vendor_table as *const u8;
    let head = unsafe { core::slice::from_raw_parts(p, 8) };
    (be32(head, 0)? == 0xd00d_feed).then(|| unsafe { core::slice::from_raw_parts(p, be32(head, 4).unwrap()) })
}

/// The first string of the root node's compatible.
pub fn compatible(d: &[u8]) -> Option<&[u8]> {
    if be32(d, 0)? != 0xd00d_feed {
        return None;
    }
    let (mut i, strings, mut depth) = (be32(d, 8)?, be32(d, 12)?, 0);
    let cstr = |at: usize| d.get(at..).map(|s| &s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())]);
    loop {
        let tok = be32(d, i)?;
        i += 4;
        match tok {
            // A node: the root's properties come before its first child.
            1 => {
                depth += 1;
                if depth > 1 {
                    return None;
                }
                i = (i + cstr(i)?.len() + 1).next_multiple_of(4);
            }
            3 => {
                let (len, name) = (be32(d, i)?, be32(d, i + 4)?);
                if cstr(strings + name)? == b"compatible" {
                    return cstr(i + 8);
                }
                i = (i + 8 + len).next_multiple_of(4);
            }
            4 => {}
            _ => return None,
        }
    }
}

/// Installs `dtb`, with the firmware's fixups.
pub unsafe fn install(bs: &BootServices, dtb: &[u8]) -> Result<(), Status> {
    unsafe {
        let mut f: *mut c_void = null_mut();
        let f = match (bs.locate_protocol)(&FIXUP, null_mut(), &mut f) {
            Status::SUCCESS => Some(f as *mut Fixup),
            _ => None,
        };
        let mut size = dtb.len();
        loop {
            let buf = pages_of(bs, size, MemoryType::ACPI_RECLAIM)?;
            ptr::copy_nonoverlapping(dtb.as_ptr(), buf, dtb.len());
            let mut room = size.div_ceil(4096) * 4096;
            // EFI_DT_APPLY_FIXUPS | EFI_DT_RESERVE_MEMORY
            match f.map_or(Status::SUCCESS, |f| ((*f).fixup)(f, buf as *mut c_void, &mut room, 3)) {
                Status::BUFFER_TOO_SMALL if room > size => {
                    let _ = (bs.free_pages)(buf as u64, size.div_ceil(4096));
                    size = room;
                }
                Status::SUCCESS => return crate::ok((bs.install_configuration_table)(&DT, buf as *const c_void)),
                s => return Err(s),
            }
        }
    }
}

/// Puts back the firmware's DeviceTree (none: null).
pub unsafe fn restore(bs: &BootServices, old: *const u8) {
    let _ = unsafe { (bs.install_configuration_table)(&DT, old as *const c_void) };
}
