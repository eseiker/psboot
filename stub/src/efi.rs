//! What the stub's parts share of UEFI.
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::table::boot::{AllocateType, BootServices, MemoryType};
use uefi_raw::table::runtime::VariableVendor;
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Boolean, Guid, Handle, Status, guid};

pub const PAGE: usize = 4096;

/// psboot's vendor GUID, for its own variables (psboot-chain's).
pub const PSBOOT: Guid = guid!("db576f29-6644-409e-b03d-2342b173d529");

pub fn ok(s: Status) -> Result<(), Status> {
    if s == Status::SUCCESS { Ok(()) } else { Err(s) }
}

/// At least `len` bytes (a page for none) of `ty`.
pub unsafe fn pages_of(bs: &BootServices, len: usize, ty: MemoryType) -> Result<*mut u8, Status> {
    let mut a = 0;
    ok(unsafe { (bs.allocate_pages)(AllocateType::ANY_PAGES, ty, len.div_ceil(PAGE).max(1), &mut a) })?;
    Ok(a as *mut u8)
}

pub unsafe fn pages(bs: &BootServices, len: usize) -> Result<*mut u8, Status> {
    unsafe { pages_of(bs, len, MemoryType::LOADER_DATA) }
}

/// What [`pages`] gave for `len`.
pub unsafe fn free_pages(bs: &BootServices, p: *mut u8, len: usize) {
    let _ = unsafe { (bs.free_pages)(p as u64, len.div_ceil(PAGE).max(1)) };
}

/// The protocol `guid`'s first instance.
pub unsafe fn locate<T>(bs: &BootServices, guid: &Guid) -> Option<*mut T> {
    let mut p: *mut c_void = null_mut();
    let s = unsafe { (bs.locate_protocol)(guid, null_mut(), &mut p) };
    (s == Status::SUCCESS && !p.is_null()).then_some(p.cast())
}

/// Handle `h`'s protocol `guid`.
pub unsafe fn protocol<T>(bs: &BootServices, h: Handle, guid: &Guid) -> Option<*mut T> {
    let mut p: *mut c_void = null_mut();
    let s = unsafe { (bs.handle_protocol)(h, guid, &mut p) };
    (s == Status::SUCCESS && !p.is_null()).then_some(p.cast())
}

/// Handle `h`'s device path, its nodes within bounds.
pub unsafe fn device_path<'a>(bs: &BootServices, h: Handle) -> Option<&'a [u8]> {
    unsafe { crate::devpath::of(protocol::<DevicePathProtocol>(bs, h, &DevicePathProtocol::GUID)?) }
}

pub fn secure_boot(st: &SystemTable) -> bool {
    flag(st, &b"SecureBoot\0".map(u16::from))
}

#[cfg(feature = "chain")]
pub fn setup_mode(st: &SystemTable) -> bool {
    flag(st, &b"SetupMode\0".map(u16::from))
}

/// Whether the global variable `name` (with its NUL) is the byte 1.
fn flag(st: &SystemTable, name: &[u16]) -> bool {
    let (mut v, mut n, mut attr) = (0u8, 1, Default::default());
    let rt = unsafe { &*st.runtime_services };
    let s = unsafe { (rt.get_variable)(name.as_ptr(), &VariableVendor::GLOBAL_VARIABLE.0, &mut attr, &mut n, &mut v) };
    s == Status::SUCCESS && v == 1
}

/// LocateHandleBuffer's, freed on drop.
pub struct Handles<'a> {
    bs: &'a BootServices,
    list: *mut Handle,
    n: usize,
}

impl<'a> Handles<'a> {
    /// Every handle, or those with `proto`.
    pub fn new(bs: &'a BootServices, proto: Option<&Guid>) -> Self {
        const ALL_HANDLES: i32 = 0;
        const BY_PROTOCOL: i32 = 2;
        let (ty, proto) = proto.map_or((ALL_HANDLES, null()), |g| (BY_PROTOCOL, g as *const Guid));
        let (mut n, mut list) = (0, null_mut());
        if unsafe { (bs.locate_handle_buffer)(ty, proto, null(), &mut n, &mut list) } != Status::SUCCESS {
            (n, list) = (0, null_mut());
        }
        Handles { bs, list, n }
    }

    pub fn iter(&self) -> impl Iterator<Item = Handle> + '_ {
        (0..self.n).map(|i| unsafe { *self.list.add(i) })
    }
}

impl Drop for Handles<'_> {
    fn drop(&mut self) {
        if !self.list.is_null() {
            let _ = unsafe { (self.bs.free_pool)(self.list.cast()) };
        }
    }
}

/// Connects every controller, recursively: drivers started since, or disks a fast boot left alone, take effect.
pub fn connect_all(bs: &BootServices) {
    for h in Handles::new(bs, None).iter() {
        let _ = unsafe { (bs.connect_controller)(h, null_mut(), null(), Boolean(1)) };
    }
}

pub fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

pub fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
