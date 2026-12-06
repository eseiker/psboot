//! LoadImage with the firmware's Security and Security2 checks hooked while a [`Hooks`] lives: the image this stub
//! vouches for passes, and under Secure Boot what shim's keys pass; the rest goes to the firmware.
use crate::efi::{locate, ok};
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::table::boot::BootServices;
use uefi_raw::{Boolean, Guid, Handle, Status, guid};

const SECURITY: Guid = guid!("a46423e3-4617-49f1-b9ff-d1bfa9115839");
const SECURITY2: Guid = guid!("94ab2f58-1438-4ef1-9152-18941a3a0e68");
pub const SHIM_LOCK: Guid = guid!("605dab50-e046-4300-abb6-3dd810dd8b23");

type Auth = unsafe extern "efiapi" fn(*const Security, u32, *const DevicePathProtocol) -> Status;
type Auth2 =
    unsafe extern "efiapi" fn(*const Security2, *const DevicePathProtocol, *mut c_void, usize, Boolean) -> Status;

#[repr(C)]
struct Security {
    auth: Auth,
}

#[repr(C)]
struct Security2 {
    auth: Auth2,
}

#[cfg(target_arch = "x86_64")]
type Verify = unsafe extern "sysv64" fn(*const c_void, u32) -> Status;
#[cfg(not(target_arch = "x86_64"))]
type Verify = unsafe extern "C" fn(*const c_void, u32) -> Status;

#[repr(C)]
struct ShimLock {
    verify: Verify,
}

/// What the hooks see: the hooks get no context of their own.
struct State {
    path: *const DevicePathProtocol,
    trusted: Option<(*const u8, usize)>,
    shim: Option<Verify>,
    auth: Option<Auth>,
    auth2: Option<Auth2>,
}

const UNHOOKED: State = State { path: null(), trusted: None, shim: None, auth: None, auth2: None };
static mut STATE: State = UNHOOKED;

fn state() -> *mut State {
    &raw mut STATE
}

unsafe extern "efiapi" fn auth(this: *const Security, st: u32, file: *const DevicePathProtocol) -> Status {
    let s = unsafe { &*state() };
    // Security has no buffer to compare: only the trusted image's own path passes.
    match (s.trusted, s.auth) {
        (Some(_), _) if file == s.path => Status::SUCCESS,
        (_, Some(f)) => unsafe { f(this, st, file) },
        _ => Status::SECURITY_VIOLATION,
    }
}

unsafe extern "efiapi" fn auth2(
    this: *const Security2,
    file: *const DevicePathProtocol,
    buf: *mut c_void,
    size: usize,
    boot: Boolean,
) -> Status {
    let s = unsafe { &*state() };
    let shim = |v: Verify| u32::try_from(size).is_ok_and(|n| unsafe { v(buf, n) } == Status::SUCCESS);
    match (s.trusted, s.shim, s.auth2) {
        (Some(t), ..) if t == (buf as *const u8, size) => Status::SUCCESS,
        (_, Some(v), _) if shim(v) => Status::SUCCESS,
        (.., Some(f)) => unsafe { f(this, file, buf, size, boot) },
        _ => Status::SECURITY_VIOLATION,
    }
}

/// The firmware's checks, hooked until dropped.
pub struct Hooks {
    security: *mut Security,
    security2: *mut Security2,
}

impl Hooks {
    /// `trusted`, loaded from `path`, passes.
    pub unsafe fn install(bs: &BootServices, path: *const DevicePathProtocol, trusted: Option<&[u8]>) -> Hooks {
        unsafe {
            let s = &mut *state();
            *s = State { path, trusted: trusted.map(|d| (d.as_ptr(), d.len())), ..UNHOOKED };
            s.shim = locate::<ShimLock>(bs, &SHIM_LOCK).map(|p| (*p).verify);
            let security = locate::<Security>(bs, &SECURITY).unwrap_or(null_mut());
            if let Some(p) = security.as_mut() {
                s.auth = Some(p.auth);
                p.auth = auth;
            }
            let security2 = locate::<Security2>(bs, &SECURITY2).unwrap_or(null_mut());
            if let Some(p) = security2.as_mut() {
                s.auth2 = Some(p.auth);
                p.auth = auth2;
            }
            Hooks { security, security2 }
        }
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        unsafe {
            let s = &mut *state();
            if let (Some(p), Some(f)) = (self.security.as_mut(), s.auth) {
                p.auth = f;
            }
            if let (Some(p), Some(f)) = (self.security2.as_mut(), s.auth2) {
                p.auth = f;
            }
            *s = UNHOOKED;
        }
    }
}

/// Loads an image: under Secure Boot one shim's keys pass too, and a
/// `trusted` one (.linux: the firmware checked this image) past the checks,
/// as systemd-stub does. Also without Secure Boot: in setup mode OVMF's
/// check refuses a buffer that has no path (Invalid Parameter).
pub unsafe fn load(
    bs: &BootServices,
    image: Handle,
    path: *const DevicePathProtocol,
    data: &[u8],
    sb: bool,
    trusted: bool,
) -> Result<Handle, Status> {
    let hooks = (sb || trusted).then(|| unsafe { Hooks::install(bs, path, trusted.then_some(data)) });
    let mut loaded: Handle = null_mut();
    let r = ok(unsafe { (bs.load_image)(Boolean(0), image, path, data.as_ptr(), data.len(), &mut loaded) });
    drop(hooks);
    if r.is_err() && !loaded.is_null() {
        let _ = unsafe { (bs.unload_image)(loaded) };
    }
    r.map(|_| loaded)
}
