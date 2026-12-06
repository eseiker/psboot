//! The firmware's TPM, through EFI_TCG2_PROTOCOL, when it has one.
use core::ffi::c_void;
use core::ptr::null_mut;
use uefi_raw::table::boot::BootServices;
use uefi_raw::{Guid, Status, guid};

const TCG2: Guid = guid!("607f766c-7455-42be-930b-e4d76db2720f");

#[repr(C)]
#[derive(Default)]
struct Capability {
    size: u8,
    structure_version: [u8; 2],
    protocol_version: [u8; 2],
    hash_algorithms: u32,
    event_logs: u32,
    present: u8,
    max_command: u16,
    max_response: u16,
    manufacturer: u32,
    banks: u32,
    active: u32,
}

#[repr(C)]
pub struct Tcg2 {
    capability: unsafe extern "efiapi" fn(*mut Tcg2, *mut Capability) -> Status,
    event_log: usize,
    pub hash_log_extend: unsafe extern "efiapi" fn(*mut Tcg2, u64, u64, u64, *const c_void) -> Status,
    submit: usize,
    active_banks: unsafe extern "efiapi" fn(*mut Tcg2, *mut u32) -> Status,
}

/// The protocol, with its version, when a TPM is there.
pub unsafe fn find(bs: &BootServices) -> Option<(*mut Tcg2, [u8; 2])> {
    unsafe {
        let mut p: *mut c_void = null_mut();
        if (bs.locate_protocol)(&TCG2, null_mut(), &mut p) != Status::SUCCESS {
            return None;
        }
        let t = p as *mut Tcg2;
        let mut c = Capability { size: size_of::<Capability>() as u8, ..Default::default() };
        let ok = ((*t).capability)(t, &mut c) == Status::SUCCESS && c.size >= 17 && c.present != 0;
        ok.then_some((t, c.protocol_version))
    }
}

/// The PCR banks the TPM has active (TCG2's hash algorithm bits), as systemd reports them: none without a TPM,
/// all with a protocol older than 1.1, which cannot tell.
pub unsafe fn active_banks(bs: &BootServices) -> u32 {
    unsafe {
        let Some((t, v)) = find(bs) else { return 0 };
        if v < [1, 1] {
            return u32::MAX;
        }
        let mut banks = 0;
        if ((*t).active_banks)(t, &mut banks) != Status::SUCCESS {
            return 0;
        }
        banks
    }
}

/// EFI_TCG2_EVENT: its size, a header (its size, version, the PCR, the event type) and what is logged.
#[repr(C, packed)]
struct Event {
    size: u32,
    header_size: u32,
    header_version: u16,
    pcr: u32,
    kind: u32,
    what: [u8; 64],
}

/// Extends PCR `pcr` with `data` in every active bank and logs it as an EV_IPL event described by `what`, as
/// systemd's tpm_log_ipl_event; whether it did.
pub unsafe fn measure(bs: &BootServices, pcr: u32, data: &[u8], what: &[u8]) -> bool {
    unsafe {
        let Some((t, _)) = find(bs) else { return false };
        let n = what.len().min(64);
        let mut e = Event { size: (18 + n) as u32, header_size: 14, header_version: 1, pcr, kind: 0xd, what: [0; 64] };
        e.what[..n].copy_from_slice(&what[..n]);
        let data_at = data.as_ptr() as u64;
        ((*t).hash_log_extend)(t, 0, data_at, data.len() as u64, (&raw const e).cast()) == Status::SUCCESS
    }
}
