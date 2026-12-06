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
mod devpath;
mod drivers;
mod dt;
mod efi;
#[cfg(target_arch = "x86_64")]
mod handover;
mod pe;
mod security;
mod text;
mod tpm;
#[cfg(all(feature = "uboot", target_arch = "x86_64"))]
mod uboot;
mod vars;
#[cfg(feature = "chain")]
mod vfat;
#[cfg(feature = "chain")]
mod wim;

use core::ffi::c_void;
use core::iter::once;
use core::ptr::{self, null, null_mut};
use efi::{ok, pages};
use pe::{Pe, loaded, section};
use security::Hooks;
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::protocol::media::LoadFile2Protocol;
use uefi_raw::table::boot::{BootServices, InterfaceType};
use uefi_raw::table::runtime::ResetType;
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
    let hooks = (sb || trusted).then(|| unsafe { Hooks::install(bs, path, trusted.then_some(data)) });
    let mut loaded: Handle = null_mut();
    let r = ok(unsafe { (bs.load_image)(Boolean(0), image, path, data.as_ptr(), data.len(), &mut loaded) });
    drop(hooks);
    if r.is_err() && !loaded.is_null() {
        let _ = unsafe { (bs.unload_image)(loaded) };
    }
    r.map(|_| loaded)
}

#[unsafe(export_name = "efi_main")]
unsafe extern "efiapi" fn main(image: Handle, st: *const SystemTable) -> Status {
    unsafe { SYSTEM = st };
    #[cfg(all(feature = "uboot", target_arch = "x86_64"))]
    unsafe {
        uboot::find(&*st)
    };
    step(1);
    let s = unsafe { run(image, st) }.unwrap_or_else(|s| s);
    step(6);
    s
}

fn step(n: u8) {
    #[cfg(all(feature = "uboot", target_arch = "x86_64"))]
    uboot::step(n);
    #[cfg(not(all(feature = "uboot", target_arch = "x86_64")))]
    let _ = n;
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
    let given = if li.load_options_size > 2 && !li.load_options.is_null() {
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
    let sb = efi::secure_boot(table);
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
    #[cfg(target_arch = "x86_64")]
    let handover = handover::entry(linux);
    #[cfg(not(target_arch = "x86_64"))]
    let handover: Option<usize> = None;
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
    #[cfg(target_arch = "x86_64")]
    if let Some(entry) = handover {
        let i = &raw const INITRD;
        let initrd = unsafe { if (*i).len == 0 { &[][..] } else { core::slice::from_raw_parts((*i).data, (*i).len) } };
        return unsafe { handover::boot(bs, kernel, st, kli, linux, entry, initrd) };
    }
    let s = unsafe { (bs.start_image)(kernel, null_mut(), null_mut()) };
    if tree {
        unsafe { dt::restore(bs, fw.map_or(null(), |d| d.as_ptr())) };
    }
    Ok(s)
}

/// For the panic handler.
static mut SYSTEM: *const SystemTable = null();

/// Says so on the console, and restarts after a while.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    if let Some(st) = unsafe { SYSTEM.as_ref() } {
        // Not the message: its locations would bring the build's paths into the image.
        let t = *text::Text::new().ascii(b"psboot-stub: internal error, restarting\r\n");
        unsafe {
            if !st.stdout.is_null() {
                let _ = ((*st.stdout).output_string)(st.stdout, t.get().as_ptr());
            }
            if let Some(bs) = st.boot_services.as_ref() {
                let _ = (bs.stall)(10_000_000);
            }
            if let Some(rt) = st.runtime_services.as_ref() {
                (rt.reset_system)(ResetType::COLD, Status::ABORTED, 0, null());
            }
        }
    }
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
        unsafe { efi::free_pages(bs, p, (len + 1) * 2) };
    }
    (image == Some(true), params == Some(true))
}
