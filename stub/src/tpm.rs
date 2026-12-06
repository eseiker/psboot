//! The firmware's TPM, through EFI_TCG2_PROTOCOL, when it has one.
use core::ffi::c_void;
use uefi_raw::table::boot::BootServices;
use uefi_raw::{Guid, Status, guid};

pub const PCR_SMBIOS: u32 = 1;
pub const PCR_KERNEL_IMAGE: u32 = 11;
pub const PCR_KERNEL_PARAMETERS: u32 = 12;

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
        let t = crate::efi::locate::<Tcg2>(bs, &TCG2)?;
        let mut c = Capability { size: size_of::<Capability>() as u8, ..Default::default() };
        // A capability too short to say whether a TPM is there says none.
        let present = core::mem::offset_of!(Capability, present) as u8;
        let ok = ((*t).capability)(t, &mut c) == Status::SUCCESS && c.size > present && c.present != 0;
        ok.then_some((t, c.protocol_version))
    }
}

/// The PCR banks the TPM has active (TCG2's hash algorithm bits): none without a TPM,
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

#[repr(C, packed)]
struct EventHeader {
    size: u32,
    version: u16,
    pcr: u32,
    kind: u32,
}

/// EFI_TCG2_EVENT, with up to 64 bytes logged.
#[repr(C, packed)]
struct Event {
    size: u32,
    header: EventHeader,
    what: [u8; 64],
}

const EV_IPL: u32 = 0xd;

/// Extends PCR `pcr` with `data` in every active bank and logs it as an EV_IPL event described by `what`, as
/// systemd's tpm_log_ipl_event; whether it did.
pub unsafe fn measure(bs: &BootServices, pcr: u32, data: &[u8], what: &[u8]) -> bool {
    unsafe { log(bs, pcr, EV_IPL, data, what) }
}

/// Extends PCR `pcr` with `data` and logs it as a `kind` event whose data is `what` (up to 64 bytes).
pub unsafe fn log(bs: &BootServices, pcr: u32, kind: u32, data: &[u8], what: &[u8]) -> bool {
    unsafe {
        let Some((t, _)) = find(bs) else { return false };
        let n = what.len().min(64);
        let header = EventHeader { size: size_of::<EventHeader>() as u32, version: 1, pcr, kind };
        let size = (size_of::<Event>() - 64 + n) as u32;
        let mut e = Event { size, header, what: [0; 64] };
        e.what[..n].copy_from_slice(&what[..n]);
        let data_at = data.as_ptr() as u64;
        ((*t).hash_log_extend)(t, 0, data_at, data.len() as u64, (&raw const e).cast()) == Status::SUCCESS
    }
}
