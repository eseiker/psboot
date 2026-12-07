//! Under U-Boot from psboot's uboot-shim (uefi/src/lib.rs): its platform's hook, which shows the steps of the boot
//! (never under Secure Boot, as nothing verified the hook), and when the shim started.
use core::ptr;
use uefi_raw::table::system::SystemTable;

/// uboot-shim's MAPSAVE and its magic there.
const MAPSAVE: usize = 0x84_7000;
const MAGIC: [u8; 8] = *b"SHIMMAP1";
/// uboot-shim's STARTED: its magic, then the TSC.
const STARTED: usize = MAPSAVE + 0xff0;
const STARTED_MAGIC: [u8; 8] = *b"SHIMTSC1";
/// uboot-shim's bda::HOOK, which points into its RESV.
const BDA_HOOK: usize = 0x4e0;
const RESV: core::ops::Range<u64> = 0x80_0000..0x90_0000;

static mut HOOK: usize = 0;
/// Under the shim: the TSC when it started, 0 when it did not say.
static mut SHIM: Option<u64> = None;

pub unsafe fn find(st: &SystemTable) {
    let v = st.firmware_vendor;
    let uboot = !v.is_null() && (0..10).all(|i| unsafe { *v.add(i) } == b"Das U-Boot"[i] as u16);
    if !uboot || unsafe { ptr::read_volatile(MAPSAVE as *const [u8; 8]) } != MAGIC {
        return;
    }
    let started = unsafe { ptr::read_volatile(STARTED as *const [u8; 8]) == STARTED_MAGIC };
    unsafe { SHIM = Some(if started { ptr::read_volatile((STARTED + 8) as *const u64) } else { 0 }) };
    let f = unsafe { ptr::read_volatile(BDA_HOOK as *const u64) };
    if !crate::efi::secure_boot(st) && RESV.contains(&f) {
        unsafe { HOOK = f as usize };
    }
}

/// Under the shim: the TSC when it started, 0 when it did not say.
pub fn shim() -> Option<u64> {
    unsafe { SHIM }
}

/// How far this stub got, for the hook, as U-Boot's "go <hook> <n>" calls it.
pub fn step(n: u8) {
    unsafe {
        if HOOK == 0 {
            return;
        }
        let arg = [b'0' + n, 0];
        let argv = [c"go".as_ptr().cast::<u8>(), arg.as_ptr()];
        let f: unsafe extern "sysv64" fn(i32, *const *const u8) -> i64 = core::mem::transmute(HOOK);
        f(2, argv.as_ptr());
    }
}
