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

/// Its properties, with their nodes' depths (the root's: 1), names and values.
fn props(d: &[u8]) -> impl Iterator<Item = (usize, &[u8], &[u8])> {
    let ok = be32(d, 0) == Some(0xd00d_feed);
    let strings = be32(d, 12).unwrap_or(0);
    let cstr = move |at: usize| d.get(at..).map(|s| &s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())]);
    let (mut i, mut depth) = (be32(d, 8).unwrap_or(0), 0);
    core::iter::from_fn(move || {
        if !ok {
            return None;
        }
        loop {
            let tok = be32(d, i)?;
            i += 4;
            match tok {
                1 => {
                    depth += 1;
                    i = (i + cstr(i)?.len() + 1).next_multiple_of(4);
                }
                2 => depth -= 1,
                3 => {
                    let (len, name) = (be32(d, i)?, be32(d, i + 4)?);
                    let value = d.get(i + 8..i + 8 + len)?;
                    i = (i + 8 + len).next_multiple_of(4);
                    return Some((depth, cstr(strings + name)?, value));
                }
                4 => {}
                _ => return None,
            }
        }
    })
}

fn first(v: &[u8]) -> &[u8] {
    &v[..v.iter().position(|&b| b == 0).unwrap_or(v.len())]
}

/// The first string of the root node's compatible.
pub fn compatible(d: &[u8]) -> Option<&[u8]> {
    props(d).find(|&(depth, name, _)| depth == 1 && name == b"compatible").map(|(_, _, v)| first(v))
}

/// Whether CPUs wait on a spin table: Linux cannot take them back to kexec.
pub fn spin_table(d: &[u8]) -> bool {
    props(d).any(|(_, name, v)| name == b"enable-method" && first(v) == b"spin-table")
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
