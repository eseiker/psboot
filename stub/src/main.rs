//! psboot's UKI stub: starts the kernel in its .linux section with the
//! arguments it was given (else its .cmdline) and, as its initrd, its .initrd
//! with any initrd that what started it registered (a loader's cpio after
//! psboot's own), where systemd-stub keeps only its own. Under Secure Boot,
//! like systemd-stub, only its own sections, and .linux past the firmware's check.
//! Build: cargo build --release --target x86_64-unknown-uefi (or aarch64-unknown-uefi).
#![no_std]
#![no_main]

use core::ffi::c_void;
use core::ptr::{self, null, null_mut};
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::protocol::media::LoadFile2Protocol;
use uefi_raw::table::boot::{AllocateType, BootServices, InterfaceType, MemoryType};
use uefi_raw::table::runtime::VariableVendor;
use uefi_raw::table::system::SystemTable;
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
    ty: 4,  // media
    sub: 3, // vendor
    len: [20, 0],
    guid: guid!("5568e427-68fc-4f3d-ac74-ca555231cc68"),
    end: [0x7f, 0xff, 4, 0],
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

fn ok(s: Status) -> Result<(), Status> {
    if s == Status::SUCCESS { Ok(()) } else { Err(s) }
}

unsafe fn rd<T: Copy>(a: *const u8) -> T {
    unsafe { ptr::read_unaligned(a as *const T) }
}

/// The section named `name` of the PE image loaded at `base`, as loaded.
unsafe fn section(base: *const u8, name: &[u8]) -> Option<&'static [u8]> {
    unsafe {
        let pe = base.add(rd::<u32>(base.add(0x3c)) as usize);
        let n = rd::<u16>(pe.add(6)) as usize;
        let first = pe.add(0x18 + rd::<u16>(pe.add(0x14)) as usize);
        (0..n).map(|i| first.add(i * 40)).find_map(|s| {
            let id = core::slice::from_raw_parts(s, 8);
            (id.starts_with(name) && id[name.len()..].iter().all(|&b| b == 0)).then(|| {
                core::slice::from_raw_parts(base.add(rd::<u32>(s.add(12)) as usize), rd::<u32>(s.add(8)) as usize)
            })
        })
    }
}

unsafe fn pages(bs: &BootServices, len: usize) -> Result<*mut u8, Status> {
    let mut a = 0;
    match unsafe {
        (bs.allocate_pages)(AllocateType::ANY_PAGES, MemoryType::LOADER_DATA, len.div_ceil(4096).max(1), &mut a)
    } {
        Status::SUCCESS => Ok(a as *mut u8),
        s => Err(s),
    }
}

/// The initrd registered before this stub ran, taken off its device path.
unsafe fn previous(bs: &BootServices) -> Result<&'static [u8], Status> {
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

#[repr(C)]
struct Security {
    auth: unsafe extern "efiapi" fn(*const Security, u32, *const DevicePathProtocol) -> Status,
}

#[repr(C)]
struct Security2 {
    auth: unsafe extern "efiapi" fn(*const Security2, *const DevicePathProtocol, *mut c_void, usize, Boolean) -> Status,
}

const SECURITY: Guid = guid!("a46423e3-4617-49f1-b9ff-d1bfa9115839");
const SECURITY2: Guid = guid!("94ab2f58-1438-4ef1-9152-18941a3a0e68");

/// .linux, which the firmware verified with the rest of this image, and what checked images before.
static mut TRUSTED: (*const u8, usize) = (null(), 0);
static mut AUTH: Option<unsafe extern "efiapi" fn(*const Security, u32, *const DevicePathProtocol) -> Status> = None;
static mut AUTH2: Option<
    unsafe extern "efiapi" fn(*const Security2, *const DevicePathProtocol, *mut c_void, usize, Boolean) -> Status,
> = None;

unsafe extern "efiapi" fn auth(this: *const Security, st: u32, file: *const DevicePathProtocol) -> Status {
    // An image from memory has no file.
    match unsafe { AUTH } {
        Some(f) if !file.is_null() => unsafe { f(this, st, file) },
        _ => Status::SUCCESS,
    }
}

unsafe extern "efiapi" fn auth2(
    this: *const Security2,
    file: *const DevicePathProtocol,
    buf: *mut c_void,
    size: usize,
    boot: Boolean,
) -> Status {
    match unsafe { (TRUSTED, AUTH2) } {
        ((t, n), _) if t == buf as *const u8 && n == size => Status::SUCCESS,
        (_, Some(f)) => unsafe { f(this, file, buf, size, boot) },
        _ => Status::SECURITY_VIOLATION,
    }
}

fn secure_boot(st: &SystemTable) -> bool {
    let name = b"SecureBoot\0".map(u16::from);
    let (mut v, mut n, mut attr) = (0u8, 1, Default::default());
    let rt = unsafe { &*st.runtime_services };
    let s = unsafe { (rt.get_variable)(name.as_ptr(), &VariableVendor::GLOBAL_VARIABLE.0, &mut attr, &mut n, &mut v) };
    s == Status::SUCCESS && v == 1
}

/// Loads .linux, under Secure Boot past the firmware's check of it: that
/// was this image's (as systemd-stub does).
unsafe fn load(bs: &BootServices, image: Handle, linux: &[u8], sb: bool) -> Result<Handle, Status> {
    unsafe {
        let (mut s1, mut s2): (*mut c_void, *mut c_void) = (null_mut(), null_mut());
        if sb {
            TRUSTED = (linux.as_ptr(), linux.len());
            if (bs.locate_protocol)(&SECURITY, null_mut(), &mut s1) == Status::SUCCESS {
                let s = &mut *(s1 as *mut Security);
                AUTH = Some(s.auth);
                s.auth = auth;
            }
            if (bs.locate_protocol)(&SECURITY2, null_mut(), &mut s2) == Status::SUCCESS {
                let s = &mut *(s2 as *mut Security2);
                AUTH2 = Some(s.auth);
                s.auth = auth2;
            }
        }
        let mut kernel: Handle = null_mut();
        let r = ok((bs.load_image)(Boolean(0), image, null(), linux.as_ptr(), linux.len(), &mut kernel));
        if let Some(f) = AUTH {
            (*(s1 as *mut Security)).auth = f;
        }
        if let Some(f) = AUTH2 {
            (*(s2 as *mut Security2)).auth = f;
        }
        r.map(|_| kernel)
    }
}

/// Under U-Boot from psboot's PS5 shim: its LED function, for "go ${led} <n>".
static mut LED: usize = 0;

/// The PS5 shim's BDA: 1 at 0x4e8, its LED function in its block at 0x4e0.
unsafe fn find_led(st: &SystemTable) {
    let v = st.firmware_vendor;
    let uboot = !v.is_null() && (0..10).all(|i| unsafe { *v.add(i) } == b"Das U-Boot"[i] as u16);
    if cfg!(target_arch = "x86_64") && uboot {
        let (ps5, f) = unsafe { (ptr::read_volatile(0x4e8 as *const u32), ptr::read_volatile(0x4e0 as *const u64)) };
        if ps5 == 1 && (0x80_0000..0x90_0000).contains(&f) {
            unsafe { LED = f as usize };
        }
    }
}

/// The power LED shows how far this stub got: blue 1, white 2, orange 4.
fn led(n: u8) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        if LED == 0 {
            return;
        }
        let arg = [b'0' + n, 0];
        let argv = [c"go".as_ptr().cast::<u8>(), arg.as_ptr()];
        let f: unsafe extern "sysv64" fn(i32, *const *const u8) -> i64 = core::mem::transmute(LED);
        f(2, argv.as_ptr());
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = n;
}

#[unsafe(export_name = "efi_main")]
unsafe extern "efiapi" fn main(image: Handle, st: *const SystemTable) -> Status {
    unsafe { find_led(&*st) };
    led(1);
    let s = unsafe { run(image, st) }.unwrap_or_else(|s| s);
    led(6);
    s
}

unsafe fn run(image: Handle, st: *const SystemTable) -> Result<Status, Status> {
    unsafe {
        let bs = &*(*st).boot_services;
        let mut li: *mut c_void = null_mut();
        ok((bs.handle_protocol)(image, &LoadedImageProtocol::GUID, &mut li))?;
        let li = &*(li as *const LoadedImageProtocol);
        let base = li.image_base as *const u8;
        let linux = section(base, b".linux").ok_or(Status::LOAD_ERROR)?;

        let own = section(base, b".initrd").unwrap_or(&[]);
        // Under Secure Boot only what was verified: this image's command line and initrd.
        let sb = secure_boot(&*st);
        let before = match previous(bs)? {
            _ if sb => &[][..],
            b => b,
        };
        led(2);
        if !own.is_empty() || !before.is_empty() {
            let at = own.len().next_multiple_of(4);
            let buf = pages(bs, at + before.len())?;
            ptr::copy_nonoverlapping(own.as_ptr(), buf, own.len());
            ptr::write_bytes(buf.add(own.len()), 0, at - own.len());
            ptr::copy_nonoverlapping(before.as_ptr(), buf.add(at), before.len());
            let initrd = &raw mut INITRD;
            (*initrd).data = buf;
            (*initrd).len = at + before.len();
            let mut h: Handle = null_mut();
            let path = &INITRD_PATH as *const _ as *const c_void;
            ok((bs.install_protocol_interface)(
                &mut h,
                &DevicePathProtocol::GUID,
                InterfaceType::NATIVE_INTERFACE,
                path,
            ))?;
            ok((bs.install_protocol_interface)(
                &mut h,
                &LoadFile2Protocol::GUID,
                InterfaceType::NATIVE_INTERFACE,
                initrd as *const c_void,
            ))?;
        }

        led(3);
        let kernel = load(bs, image, linux, sb)?;
        led(4);
        let mut kli: *mut c_void = null_mut();
        ok((bs.handle_protocol)(kernel, &LoadedImageProtocol::GUID, &mut kli))?;
        let kli = &mut *(kli as *mut LoadedImageProtocol);
        // The arguments given (UCS-2, NUL included), else .cmdline.
        let cmdline = section(base, b".cmdline");
        if li.load_options_size > 2 && !(sb && cmdline.is_some()) {
            kli.load_options = li.load_options;
            kli.load_options_size = li.load_options_size;
        } else if let Some(c) = cmdline {
            let c = &c[..c.iter().position(|&b| b == 0).unwrap_or(c.len())];
            let w = pages(bs, (c.len() + 1) * 2)? as *mut u16;
            for (i, &b) in c.iter().enumerate() {
                *w.add(i) = b as u16;
            }
            *w.add(c.len()) = 0;
            kli.load_options = w as *const c_void;
            kli.load_options_size = ((c.len() + 1) * 2) as u32;
        }
        led(5);
        Ok((bs.start_image)(kernel, null_mut(), null_mut()))
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
