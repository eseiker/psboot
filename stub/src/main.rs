//! psboot's UKI stub: starts the kernel in its .linux section with the
//! arguments it was given (else its .cmdline) and, as its initrd, its .initrd
//! with any initrd that what started it registered (a loader's cpio after
//! psboot's own), where systemd-stub keeps only its own. Under Secure Boot,
//! like systemd-stub, only its own sections and verified addons', and .linux
//! past the firmware's check. systemd-stub's addons (addon.rs), .ucode and
//! DeviceTrees (dt.rs) work as there, and its EFI variables say where this image came from (vars.rs). With the
//! chain feature it starts an image in a file after a restart when psboot asks for it (chain.rs).
//! Build: cargo build --release --target x86_64-unknown-uefi (or aarch64-unknown-uefi).
#![no_std]
#![no_main]

mod addon;
#[cfg(feature = "chain")]
mod chain;
mod drivers;
mod dt;
mod tpm;
mod vars;
#[cfg(feature = "chain")]
mod vfat;
#[cfg(feature = "chain")]
mod wim;

use core::ffi::c_void;
use core::iter::once;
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

/// The image `li` is of, as the firmware loaded it.
unsafe fn loaded(li: &LoadedImageProtocol) -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(li.image_base as *const u8, li.image_size as usize) }
}

/// The little-endian number of `n` bytes at `at`, when `b` is that long.
fn le(b: &[u8], at: usize, n: usize) -> Option<usize> {
    Some(b.get(at..at + n)?.iter().rev().fold(0, |v, &x| v << 8 | x as usize))
}

/// The section table of the PE `image`: each section's name (without its NULs) and data, as loaded; none for one
/// that its headers put outside the image.
fn table(image: &[u8]) -> impl Iterator<Item = (&[u8], Option<&[u8]>)> {
    let pe = le(image, 0x3c, 4);
    let n = pe.and_then(|pe| le(image, pe + 6, 2)).unwrap_or(0);
    let first = pe.and_then(|pe| Some(pe + 0x18 + le(image, pe + 0x14, 2)?));
    (0..n).map_while(move |i| {
        let s = first? + i * 40;
        let id = image.get(s..s + 8)?;
        let id = &id[..id.iter().position(|&b| b == 0).unwrap_or(8)];
        Some((id, (|| image.get(le(image, s + 12, 4)?..)?.get(..le(image, s + 8, 4)?))()))
    })
}

/// A PE's sections as one of a UKI's profiles sees them: the profile's own (those after its .profile, up to the
/// next), else the base's (those before the first .profile), as systemd-stub has it.
#[derive(Clone, Copy)]
struct Pe<'a> {
    image: &'a [u8],
    base: usize,
    own: (usize, usize),
}

impl<'a> Pe<'a> {
    fn whole(image: &'a [u8]) -> Self {
        Pe { image, base: usize::MAX, own: (0, 0) }
    }

    /// Profile `n`; none when the image has no such profile (profile 0 is the whole image without any).
    fn profile(image: &'a [u8], n: usize) -> Option<Self> {
        let mut at = table(image).enumerate().filter(|(_, (id, _))| *id == b".profile").map(|(i, _)| i);
        let Some(base) = at.next() else { return (n == 0).then(|| Pe::whole(image)) };
        let start = if n == 0 { base } else { at.nth(n - 1)? };
        let end = table(image).enumerate().skip(start + 1).find(|(_, (id, _))| *id == b".profile").map(|(i, _)| i);
        Some(Pe { image, base, own: (start, end.unwrap_or(usize::MAX)) })
    }

    fn sections(self, name: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
        let (lo, hi) = self.own;
        let own = move |i: usize| lo < i && i < hi;
        let mine = table(self.image).enumerate().any(|(i, (id, _))| own(i) && id == name);
        table(self.image)
            .enumerate()
            .filter(move |&(i, (id, _))| id == name && if mine { own(i) } else { i < self.base })
            .filter_map(|(_, (_, d))| d)
    }

    fn section(self, name: &'a [u8]) -> Option<&'a [u8]> {
        self.sections(name).next()
    }
}

fn section<'a>(image: &'a [u8], name: &'a [u8]) -> Option<&'a [u8]> {
    Pe::whole(image).section(name)
}

unsafe fn pages_of(bs: &BootServices, len: usize, ty: MemoryType) -> Result<*mut u8, Status> {
    let mut a = 0;
    match unsafe { (bs.allocate_pages)(AllocateType::ANY_PAGES, ty, len.div_ceil(4096).max(1), &mut a) } {
        Status::SUCCESS => Ok(a as *mut u8),
        s => Err(s),
    }
}

unsafe fn pages(bs: &BootServices, len: usize) -> Result<*mut u8, Status> {
    unsafe { pages_of(bs, len, MemoryType::LOADER_DATA) }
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
const SHIM_LOCK: Guid = guid!("605dab50-e046-4300-abb6-3dd810dd8b23");

#[cfg(target_arch = "x86_64")]
type Verify = unsafe extern "sysv64" fn(*const c_void, u32) -> Status;
#[cfg(not(target_arch = "x86_64"))]
type Verify = unsafe extern "C" fn(*const c_void, u32) -> Status;

/// shim's protocol: checks an image with its keys (its MOK list too).
#[repr(C)]
struct ShimLock {
    verify: Verify,
}

/// .linux, which the firmware verified with the rest of this image, shim's check, and what checked images before.
static mut TRUSTED: (*const u8, usize) = (null(), 0);
static mut TRUSTED_PATH: *const DevicePathProtocol = null();
static mut SHIM: Option<Verify> = None;
static mut AUTH: Option<unsafe extern "efiapi" fn(*const Security, u32, *const DevicePathProtocol) -> Status> = None;
static mut AUTH2: Option<
    unsafe extern "efiapi" fn(*const Security2, *const DevicePathProtocol, *mut c_void, usize, Boolean) -> Status,
> = None;

unsafe extern "efiapi" fn auth(this: *const Security, st: u32, file: *const DevicePathProtocol) -> Status {
    // Security has no buffer to compare: only the trusted image's own path passes.
    match unsafe { (TRUSTED, TRUSTED_PATH, AUTH) } {
        ((t, _), p, _) if !t.is_null() && file == p => Status::SUCCESS,
        (.., Some(f)) => unsafe { f(this, st, file) },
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
    match unsafe { (TRUSTED, SHIM, AUTH2) } {
        ((t, n), ..) if !t.is_null() && t == buf as *const u8 && n == size => Status::SUCCESS,
        (_, Some(v), _) if u32::try_from(size).is_ok_and(|n| unsafe { v(buf, n) } == Status::SUCCESS) => {
            Status::SUCCESS
        }
        (.., Some(f)) => unsafe { f(this, file, buf, size, boot) },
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

/// Loads an image: under Secure Boot one shim's keys pass too, and a
/// `trusted` one (.linux: the firmware checked this image) past the checks,
/// as systemd-stub does. Also without Secure Boot: in setup mode OVMF's
/// check refuses a buffer that has no path (Invalid Parameter).
unsafe fn load(
    bs: &BootServices,
    image: Handle,
    path: *const DevicePathProtocol,
    data: &[u8],
    sb: bool,
    trusted: bool,
) -> Result<Handle, Status> {
    unsafe {
        let (mut s1, mut s2): (*mut c_void, *mut c_void) = (null_mut(), null_mut());
        if sb || trusted {
            TRUSTED = if trusted { (data.as_ptr(), data.len()) } else { (null(), 0) };
            TRUSTED_PATH = path;
            let mut shim: *mut c_void = null_mut();
            if (bs.locate_protocol)(&SHIM_LOCK, null_mut(), &mut shim) == Status::SUCCESS {
                SHIM = Some((*(shim as *const ShimLock)).verify);
            }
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
        let r = ok((bs.load_image)(Boolean(0), image, path, data.as_ptr(), data.len(), &mut kernel));
        if let Some(f) = AUTH {
            (*(s1 as *mut Security)).auth = f;
        }
        if let Some(f) = AUTH2 {
            (*(s2 as *mut Security2)).auth = f;
        }
        (AUTH, AUTH2, SHIM, TRUSTED, TRUSTED_PATH) = (None, None, None, (null(), 0), null());
        if r.is_err() && !kernel.is_null() {
            let _ = (bs.unload_image)(kernel);
        }
        r.map(|_| kernel)
    }
}

/// Under U-Boot from psboot's uboot-shim: its platform's hook, which shows the steps of the boot.
static mut HOOK: usize = 0;

/// uboot-shim's (uefi/src/lib.rs): its magic at MAPSAVE, the hook at bda::HOOK, inside RESV.
unsafe fn find_hook(st: &SystemTable) {
    let v = st.firmware_vendor;
    let uboot = !v.is_null() && (0..10).all(|i| unsafe { *v.add(i) } == b"Das U-Boot"[i] as u16);
    if cfg!(target_arch = "x86_64") && uboot {
        let (magic, f) =
            unsafe { (ptr::read_volatile(0x84_7000 as *const [u8; 8]), ptr::read_volatile(0x4e0 as *const u64)) };
        if magic == *b"SHIMMAP1" && (0x80_0000..0x90_0000).contains(&f) {
            unsafe { HOOK = f as usize };
        }
    }
}

/// How far this stub got, for the hook, as U-Boot's "go <hook> <n>" calls it.
fn step(n: u8) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        if HOOK == 0 {
            return;
        }
        let arg = [b'0' + n, 0];
        let argv = [c"go".as_ptr().cast::<u8>(), arg.as_ptr()];
        let f: unsafe extern "sysv64" fn(i32, *const *const u8) -> i64 = core::mem::transmute(HOOK);
        f(2, argv.as_ptr());
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = n;
}

#[unsafe(export_name = "efi_main")]
unsafe extern "efiapi" fn main(image: Handle, st: *const SystemTable) -> Status {
    unsafe { find_hook(&*st) };
    step(1);
    let s = unsafe { run(image, st) }.unwrap_or_else(|s| s);
    step(6);
    s
}

/// Up to this many parts make the initrd.
const PARTS: usize = 2 * addon::MAX + 3;

/// A section's text: up to its NUL, without the spaces around it.
fn text(s: &[u8]) -> &[u8] {
    s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())].trim_ascii()
}

/// `parts` one after the other in `buf`, each with zeros after it to a multiple of 4.
fn join(parts: &[&[u8]], buf: &mut [u8]) {
    let mut at = 0;
    for p in parts {
        let end = at + p.len().next_multiple_of(4);
        buf[at..at + p.len()].copy_from_slice(p);
        buf[at + p.len()..end].fill(0);
        at = end;
    }
}

/// `parts` as the initrd, when there is any: INITRD, which with `offer` the kernel's EFI stub finds on LoadFile2.
unsafe fn initrd(bs: &BootServices, parts: &[&[u8]], offer: bool) -> Result<(), Status> {
    let len: usize = parts.iter().map(|p| p.len().next_multiple_of(4)).sum();
    if len == 0 {
        return Ok(());
    }
    let buf = unsafe { core::slice::from_raw_parts_mut(pages(bs, len)?, len) };
    join(parts, buf);
    let initrd = &raw mut INITRD;
    unsafe {
        (*initrd).data = buf.as_ptr();
        (*initrd).len = len;
    }
    if offer {
        let mut h: Handle = null_mut();
        let path = &INITRD_PATH as *const _ as *const c_void;
        ok(unsafe {
            (bs.install_protocol_interface)(&mut h, &DevicePathProtocol::GUID, InterfaceType::NATIVE_INTERFACE, path)
        })?;
        ok(unsafe {
            (bs.install_protocol_interface)(
                &mut h,
                &LoadFile2Protocol::GUID,
                InterfaceType::NATIVE_INTERFACE,
                initrd as *const c_void,
            )
        })?;
    }
    Ok(())
}

/// The kernel's arguments in `w`, a NUL after them: `given`, else `own`, then each of `extra` after a space.
/// Returns how many characters they are.
fn arguments<'a>(w: &mut [u16], given: &[u16], own: &[u8], extra: impl Iterator<Item = &'a [u8]>) -> usize {
    let mut at = 0;
    for c in given.iter().copied().chain(own.iter().map(|&b| b as u16)) {
        w[at] = c;
        at += 1;
    }
    for t in extra {
        if at > 0 {
            w[at] = b' ' as u16;
            at += 1;
        }
        for &b in t {
            w[at] = b as u16;
            at += 1;
        }
    }
    w[at] = 0;
    at
}

/// The profile an "@<n>" before the arguments chooses (else 0), and the arguments after it and one space.
fn chosen(given: &[u16]) -> (usize, &[u16]) {
    let digits = given.iter().skip(1).take_while(|c| (b'0' as u16..=b'9' as u16).contains(c)).count();
    let rest = &given[(1 + digits).min(given.len())..];
    if given.first() != Some(&(b'@' as u16))
        || digits == 0
        || digits > 9
        || rest.first().is_some_and(|&c| c != b' ' as u16)
    {
        return (0, given);
    }
    let n = given[1..=digits].iter().fold(0, |n, &c| n * 10 + (c - b'0' as u16) as usize);
    (n, rest.get(1..).unwrap_or(&[]))
}

unsafe fn run(image: Handle, st: *const SystemTable) -> Result<Status, Status> {
    let (table, bs) = unsafe { (&*st, &*(*st).boot_services) };
    #[cfg(feature = "chain")]
    if let Some(s) = unsafe { chain::take(table, bs, image) } {
        return Ok(s);
    }
    let mut li: *mut c_void = null_mut();
    ok(unsafe { (bs.handle_protocol)(image, &LoadedImageProtocol::GUID, &mut li) })?;
    let li = unsafe { &*(li as *const LoadedImageProtocol) };
    // The arguments given (UCS-2), an "@<n>" before them choosing a profile of this UKI, as systemd-stub's.
    let given = if li.load_options_size > 2 {
        let (o, n) = (li.load_options as *const u16, li.load_options_size as usize / 2);
        let o = unsafe { core::slice::from_raw_parts(o, n) };
        &o[..o.iter().position(|&c| c == 0).unwrap_or(o.len())]
    } else {
        &[]
    };
    let (profile, given) = chosen(given);
    let this = Pe::profile(unsafe { loaded(li) }, profile).ok_or(Status::NOT_FOUND)?;
    let linux = this.section(b".linux").ok_or(Status::LOAD_ERROR)?;
    let loader = unsafe { vars::export(table, bs, li, profile) };
    // Under Secure Boot only what was verified: this image's sections, the drivers' and the addons'.
    let sb = secure_boot(table);
    if loader {
        unsafe { drivers::load(bs, image, li, sb) };
    }
    let addons = unsafe { addon::load(bs, image, li, sb) };
    let all = || once(this).chain(addons.iter().map(Pe::whole));
    let before = match unsafe { previous(bs) }? {
        _ if sb => &[][..],
        b => b,
    };
    step(2);
    // Microcode first, then the initrds, the one given last.
    let mut parts = [&[][..]; PARTS];
    let mut n = 0;
    for p in all().filter_map(|b| b.section(b".ucode")).chain(all().filter_map(|b| b.section(b".initrd"))) {
        parts[n] = p;
        n += 1;
    }
    parts[n] = before;
    let handover = handover_entry(linux);
    unsafe { initrd(bs, &parts[..=n], handover.is_none()) }?;

    // The last .dtb, or a .dtbauto for the firmware's machine, of this image and then the addons.
    let fw = dt::firmware(table);
    let machine = fw.and_then(dt::compatible);
    let tree = all().fold(None, |t, b| {
        let auto = b.sections(b".dtbauto").find(|d| machine.is_some() && dt::compatible(d) == machine);
        auto.or(b.section(b".dtb")).or(t)
    });
    // CPUs on a spin table that Linux started cannot be taken back for kexec: psboot keeps to one, and
    // the next kernel starts them.
    let spin = tree.or(fw).is_some_and(dt::spin_table);
    let tree = tree.is_some_and(|d| unsafe { dt::install(bs, d) }.is_ok());

    step(3);
    let kernel = unsafe { load(bs, image, null(), linux, sb, true) }?;
    step(4);
    let mut kli: *mut c_void = null_mut();
    ok(unsafe { (bs.handle_protocol)(kernel, &LoadedImageProtocol::GUID, &mut kli) })?;
    let kli = unsafe { &mut *(kli as *mut LoadedImageProtocol) };
    // The arguments given, else .cmdline (only it under Secure Boot), then the addons'.
    let cmdline = this.section(b".cmdline");
    let given = if sb && cmdline.is_some() { &[] } else { given };
    let own = if given.is_empty() { cmdline.map_or(&[][..], text) } else { &[] };
    let extra = || {
        let one = spin.then_some(&b"nr_cpus=1"[..]);
        addons.iter().filter_map(|b| section(b, b".cmdline")).map(text).filter(|t| !t.is_empty()).chain(one)
    };
    let len = given.len() + own.len() + extra().map(|t| t.len() + 1).sum::<usize>();
    if len > 0 {
        let w = unsafe { core::slice::from_raw_parts_mut(pages(bs, (len + 1) * 2)? as *mut u16, len + 1) };
        let n = arguments(w, given, own, extra());
        kli.load_options = w.as_ptr() as *const c_void;
        kli.load_options_size = ((n + 1) * 2) as u32;
    }
    if !loader {
        let (image, params) = unsafe { measure(bs, this, profile, machine, given, &extra) };
        unsafe { vars::measured(table, image, params, false) };
    }
    step(5);
    if let Some(entry) = handover {
        return unsafe { handover_boot(bs, kernel, st, kli, linux, entry) };
    }
    let s = unsafe { (bs.start_image)(kernel, null_mut(), null_mut()) };
    if tree {
        unsafe { dt::restore(bs, fw.map_or(null(), |d| d.as_ptr())) };
    }
    Ok(s)
}

/// x86: where the kernel's 64-bit EFI handover entry is from its image's start. psboot boots through it, its
/// initrd in boot_params: started from its PE entry, the kernel's EFI stub would load the initrd from LoadFile2
/// and describe it in an INITRD config table, which outlives it, and which kernels kexec'd later read and wipe,
/// over whatever is there by then.
#[cfg(target_arch = "x86_64")]
fn handover_entry(linux: &[u8]) -> Option<usize> {
    let u16_at = |o: usize| linux.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| linux.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let ok = linux.get(0x202..0x206) == Some(b"HdrS") && u16_at(0x206)? >= 0x20b && u16_at(0x236)? & 8 != 0;
    let off = u32_at(0x264).filter(|&o| ok && o != 0)?;
    Some((*linux.get(0x1f1)? as usize + 1) * 512 + off as usize + 0x200)
}

#[cfg(not(target_arch = "x86_64"))]
fn handover_entry(_: &[u8]) -> Option<usize> {
    None
}

/// Starts the kernel at its handover entry with boot_params: its setup header, the command line, the initrd.
#[cfg(target_arch = "x86_64")]
unsafe fn handover_boot(
    bs: &BootServices,
    kernel: Handle,
    st: *const SystemTable,
    kli: &LoadedImageProtocol,
    linux: &[u8],
    entry: usize,
) -> Result<Status, Status> {
    unsafe {
        let bp = pages(bs, 4096)?;
        ptr::write_bytes(bp, 0, 4096);
        let end = (0x202 + linux[0x201] as usize).min(0x290);
        ptr::copy_nonoverlapping(linux.as_ptr().add(0x1f1), bp.add(0x1f1), end - 0x1f1);
        *bp.add(0x210) = 0xff;
        let set = |lo: usize, hi: usize, v: u64| {
            ptr::write_unaligned(bp.add(lo) as *mut u32, v as u32);
            ptr::write_unaligned(bp.add(hi) as *mut u32, (v >> 32) as u32);
        };
        // The load options, as ASCII.
        let n = kli.load_options_size as usize / 2;
        let w =
            core::slice::from_raw_parts(kli.load_options as *const u16, if kli.load_options.is_null() { 0 } else { n });
        let cmdline = pages(bs, w.len() + 1)?;
        let mut at = 0;
        for &c in w.iter().take_while(|&&c| c != 0) {
            *cmdline.add(at) = if c < 0x80 { c as u8 } else { b'?' };
            at += 1;
        }
        *cmdline.add(at) = 0;
        set(0x228, 0x0c8, cmdline as u64);
        let initrd = &raw const INITRD;
        if (*initrd).len > 0 {
            set(0x218, 0x0c0, (*initrd).data as u64);
            set(0x21c, 0x0c4, (*initrd).len as u64);
        }
        let f: unsafe extern "sysv64" fn(Handle, *const SystemTable, *mut u8) =
            core::mem::transmute(kli.image_base as usize + entry);
        f(kernel, st, bp);
        Err(Status::LOAD_ERROR)
    }
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn handover_boot(
    _: &BootServices,
    _: Handle,
    _: *const SystemTable,
    _: &LoadedImageProtocol,
    _: &[u8],
    _: usize,
) -> Result<Status, Status> {
    Err(Status::UNSUPPORTED)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

/// The sections systemd-stub measures, in its order: its unified sections but .pcrsig.
const MEASURED: [&[u8]; 14] = [
    b".linux",
    b".osrel",
    b".cmdline",
    b".initrd",
    b".ucode",
    b".splash",
    b".dtb",
    b".uname",
    b".sbat",
    b".pcrpkey",
    b".profile",
    b".dtbauto",
    b".hwids",
    b".efifw",
];

/// What systemd-stub measures of a UKI it starts: the profile's number unless 0 (PCR 12), the profile's sections,
/// each its name with a NUL and then its data (PCR 11), the arguments it was given and then the addons' (PCR 12),
/// as UCS-2 with a NUL. Whether it measured the image, and the parameters.
unsafe fn measure<'a, I: Iterator<Item = &'a [u8]>>(
    bs: &BootServices,
    this: Pe,
    profile: usize,
    machine: Option<&[u8]>,
    given: &[u16],
    extra: &dyn Fn() -> I,
) -> (bool, bool) {
    if unsafe { tpm::find(bs) }.is_none() {
        return (false, false);
    }
    let words = |w: &[u16]| unsafe { core::slice::from_raw_parts(w.as_ptr().cast::<u8>(), w.len() * 2) };
    let mut params = None;
    let mut add = |ok: bool| params = Some(params.unwrap_or(true) && ok);
    if profile > 0 {
        let mut n = [0u16; 11];
        let len = (profile.ilog10() + 1) as usize;
        let mut p = profile;
        for i in (0..len).rev() {
            n[i] = b'0' as u16 + (p % 10) as u16;
            p /= 10;
        }
        add(unsafe { tpm::measure(bs, 12, words(&n[..=len]), b"Profile") });
    }
    let mut image = None;
    for name in MEASURED {
        let auto = || this.sections(name).find(|d| machine.is_some() && dt::compatible(d) == machine);
        let Some(data) = (if name == b".dtbauto" { auto() } else { this.section(name) }) else { continue };
        let mut z = [0u8; 9];
        z[..name.len()].copy_from_slice(name);
        let ok = unsafe { tpm::measure(bs, 11, &z[..=name.len()], name) && tpm::measure(bs, 11, data, name) };
        image = Some(image.unwrap_or(true) && ok);
    }
    let len = given.len().max(extra().map(|t| t.len() + 1).sum());
    if let Ok(p) = unsafe { pages(bs, (len + 1) * 2) } {
        let w = unsafe { core::slice::from_raw_parts_mut(p as *mut u16, len + 1) };
        if !given.is_empty() {
            let n = arguments(w, given, &[], core::iter::empty());
            add(unsafe { tpm::measure(bs, 12, words(&w[..=n]), b"Load options") });
        }
        let n = arguments(w, &[], &[], extra());
        if n > 0 {
            add(unsafe { tpm::measure(bs, 12, words(&w[..=n]), b"Addon load options") });
        }
        let _ = unsafe { (bs.free_pages)(p as u64, (len + 1).div_ceil(2048).max(1)) };
    }
    (image == Some(true), params == Some(true))
}
