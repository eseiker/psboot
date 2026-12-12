//! psboot's UKI stub, systemd-stub compatible: starts .linux with its .initrd and any initrd a loader registered
//! before it, the arguments given (else .cmdline), addons, .ucode and DeviceTrees; with `chain`, PsbootChain's image.
#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]

mod addon;
#[cfg(feature = "chain")]
mod chain;
mod console;
mod devpath;
mod drivers;
mod dt;
mod efi;
#[cfg(target_arch = "x86_64")]
mod handover;
mod initrd;
mod measure;
mod pe;
mod security;
mod text;
mod time;
mod tpm;
#[cfg(all(feature = "uboot", target_arch = "x86_64"))]
mod uboot;
mod vars;
#[cfg(feature = "chain")]
mod vfat;
#[cfg(feature = "chain")]
mod wim;

use addon::Addons;
use core::ffi::c_void;
use core::iter::once;
use core::ptr::{null, null_mut};
use efi::pages;
use pe::{Pe, loaded, section};
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::table::boot::BootServices;
use uefi_raw::table::system::SystemTable;
use uefi_raw::{Guid, Handle, Status, guid};

#[unsafe(export_name = "efi_main")]
unsafe extern "efiapi" fn main(image: Handle, st: *const SystemTable) -> Status {
    let start = time::ticks();
    unsafe { SYSTEM = st };
    #[cfg(all(feature = "uboot", target_arch = "x86_64"))]
    unsafe {
        uboot::find(&*st)
    };
    step(1);
    let s = unsafe { run(image, st, start) }.unwrap_or_else(|s| s);
    step(6);
    s
}

fn step(n: u8) {
    #[cfg(all(feature = "uboot", target_arch = "x86_64"))]
    uboot::step(n);
    #[cfg(not(all(feature = "uboot", target_arch = "x86_64")))]
    let _ = n;
}

/// Whether this stub is the boot loader (no loader set LoaderInfo), or one started it. A boot loader starts
/// drop-in drivers; psboot measures what it boots itself, where a stub measures its UKI.
#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    Loader,
    Stub,
}

unsafe fn run(image: Handle, st: *const SystemTable, start: u64) -> Result<Status, Status> {
    let (table, bs) = unsafe { (&*st, &*(*st).boot_services) };
    #[cfg(feature = "chain")]
    if let Some(s) = unsafe { chain::take(table, bs, image) } {
        return Ok(s);
    }
    let li = unsafe { efi::protocol::<LoadedImageProtocol>(bs, image, &LoadedImageProtocol::GUID) };
    let li = unsafe { &*li.ok_or(Status::LOAD_ERROR)? };
    let (profile, given) = chosen(unsafe { load_options(bs, image, li) });
    let this = Pe::profile(unsafe { loaded(li) }, profile).ok_or(Status::NOT_FOUND)?;
    let linux = this.section(b".linux").ok_or(Status::LOAD_ERROR)?;
    let role = unsafe { vars::export(table, bs, li, profile, start) };
    // Under Secure Boot only what was verified: this image's sections, the drivers' and the addons'.
    let sb = efi::secure_boot(table);
    // Before the drivers and the console mode, which take their time.
    let menu = role == Role::Loader && unsafe { console::key(table, bs) };
    let dir = if role == Role::Loader { unsafe { vars::dir_option(bs, li) } } else { None };
    if role == Role::Loader {
        unsafe { drivers::load(bs, image, li, sb) };
        unsafe { console::set(table, bs, li) };
    }
    let addons = unsafe { addon::load(bs, image, li, sb) };
    let all = || once(this).chain(addons.iter().map(Pe::whole));
    step(2);
    // Not the PE entry: Linux's EFI stub would leave an INITRD table that kernels kexec'd later wipe (handover.rs).
    #[cfg(target_arch = "x86_64")]
    let handover = handover::entry(linux);
    #[cfg(not(target_arch = "x86_64"))]
    let handover: Option<usize> = None;
    unsafe { assemble_initrd(bs, all, sb, handover.is_none()) }?;
    let tree = unsafe { pick_devicetree(table, bs, all) };
    step(3);
    let kernel = unsafe { security::load(bs, image, null(), linux, sb, true) }?;
    step(4);
    let kli = unsafe { efi::protocol::<LoadedImageProtocol>(bs, kernel, &LoadedImageProtocol::GUID) };
    let kli = unsafe { &mut *kli.ok_or(Status::LOAD_ERROR)? };
    let args = build_cmdline(this, given, sb, &addons, tree.spin, menu, dir);
    unsafe { args.set(bs, kli) }?;
    if role == Role::Stub {
        let (image, params) = unsafe { measure::measure(bs, this, profile, tree.machine, &args) };
        unsafe { vars::measured(table, image, params, false) };
        // As the loader psboot sets them again: removing them first would only be two more writes to NVRAM.
        unsafe { vars::forget_earlier(table, bs) };
    }
    step(5);
    unsafe { vars::starting(table) };
    unsafe { start_kernel(st, kernel, kli, linux, handover, &tree) }
}

/// What the kernel returned, if it did; the firmware's tree back in place.
unsafe fn start_kernel(
    st: *const SystemTable,
    kernel: Handle,
    kli: &LoadedImageProtocol,
    linux: &[u8],
    handover: Option<usize>,
    tree: &Tree,
) -> Result<Status, Status> {
    let bs = unsafe { &*(*st).boot_services };
    #[cfg(target_arch = "x86_64")]
    if let Some(entry) = handover {
        unsafe { measure::linux(bs, kli, initrd::get()) };
        return unsafe { handover::boot(bs, kernel, st, kli, linux, entry, initrd::get()) };
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (kli, linux, handover);
    let s = unsafe { (bs.start_image)(kernel, null_mut(), null_mut()) };
    if tree.installed {
        unsafe { dt::restore(bs, tree.firmware.map_or(null(), |d| d.as_ptr())) };
    }
    Ok(s)
}

const SHELL_PARAMETERS: Guid = guid!("752f3136-4e16-4fdc-a22a-e5f46812f4ca");

/// The arguments given (UCS-2) up to their NUL, as systemd-stub takes them: none when they start with a control
/// character (a boot entry's data, not text), and after the program's name when the UEFI Shell started this image.
unsafe fn load_options(bs: &BootServices, image: Handle, li: &LoadedImageProtocol) -> &'static [u16] {
    let o = li.load_options as *const u16;
    if o.is_null() || !o.is_aligned() || li.load_options_size <= 2 {
        return &[];
    }
    let o = unsafe { core::slice::from_raw_parts(o, li.load_options_size as usize / 2) };
    let o = &o[..o.iter().position(|&c| c == 0).unwrap_or(o.len())];
    if o.first().is_none_or(|&c| c < 0x20) {
        return &[];
    }
    match unsafe { efi::protocol::<c_void>(bs, image, &SHELL_PARAMETERS) } {
        Some(_) => after_word(o),
        None => o,
    }
}

/// `o` after its first word, quoted parts of it kept whole, and the spaces around it.
fn after_word(o: &[u16]) -> &[u16] {
    let spaces = |o: &[u16]| o.iter().take_while(|&&c| c == b' ' as u16).count();
    let o = &o[spaces(o)..];
    let mut quoted = false;
    let word = o.iter().take_while(|&&c| {
        quoted ^= c == b'"' as u16;
        quoted || c != b' ' as u16
    });
    let o = &o[word.count()..];
    &o[spaces(o)..]
}

/// Up to this many parts make the initrd.
const PARTS: usize = 2 * addon::MAX + 3;

/// Microcode first, then the initrds, the one a loader registered last (not under Secure Boot).
unsafe fn assemble_initrd<I: Iterator<Item = Pe<'static>>>(
    bs: &BootServices,
    all: impl Fn() -> I,
    sb: bool,
    offer: bool,
) -> Result<(), Status> {
    let before = match unsafe { initrd::previous(bs) }? {
        _ if sb => &[][..],
        b => b,
    };
    let mut parts = [&[][..]; PARTS];
    let mut n = 0;
    for p in all().filter_map(|b| b.section(b".ucode")).chain(all().filter_map(|b| b.section(b".initrd"))) {
        parts[n] = p;
        n += 1;
    }
    parts[n] = before;
    unsafe { initrd::install(bs, &parts[..=n], offer) }
}

struct Tree {
    firmware: Option<&'static [u8]>,
    /// The firmware's machine, its tree's first compatible.
    machine: Option<&'static [u8]>,
    installed: bool,
    /// CPUs wait on a spin table: Linux cannot take them back for kexec.
    spin: bool,
}

/// The last .dtb, or a .dtbauto for the firmware's machine, of this image and then the addons, installed.
unsafe fn pick_devicetree<I: Iterator<Item = Pe<'static>>>(
    st: &SystemTable,
    bs: &BootServices,
    all: impl Fn() -> I,
) -> Tree {
    let firmware = dt::firmware(st);
    let machine = firmware.and_then(dt::compatible);
    let tree = all().fold(None, |t, b| {
        let auto = b.sections(b".dtbauto").find(|d| machine.is_some() && dt::compatible(d) == machine);
        auto.or(b.section(b".dtb")).or(t)
    });
    let spin = tree.or(firmware).is_some_and(dt::spin_table);
    let installed = tree.is_some_and(|d| unsafe { dt::install(bs, d) }.is_ok());
    Tree { firmware, machine, installed, spin }
}

/// The kernel's arguments: `given`, else this image's .cmdline, then the addons', for CPUs on a spin table
/// nr_cpus=1 (psboot keeps to one CPU, and the next kernel starts them), and for a key pressed at the firmware's
/// console psboot's menu without a countdown; as the boot loader, the partition it was started from (`psboot.dir=`).
pub struct Args<'a> {
    pub given: &'static [u16],
    own: &'static [u8],
    addons: &'a Addons,
    spin: bool,
    menu: bool,
    dir: Option<&'static [u8]>,
}

/// The option [`vars::dir_option`] gives, unless the arguments name the directory themselves.
const DIR: &[u8] = b"psboot.dir=";

impl Args<'_> {
    pub fn extra(&self) -> impl Iterator<Item = &'static [u8]> + '_ {
        let one = self.spin.then_some(&b"nr_cpus=1"[..]);
        let menu = self.menu.then_some(&b"psboot.menu=18446744073709551615"[..]);
        let addons = self.addons.iter().filter_map(|b| section(b, b".cmdline")).map(text);
        let named = |t: &[u8]| t.windows(DIR.len()).any(|w| w == DIR);
        let given: &[u16] = self.given;
        let dir = self.dir.filter(|_| {
            !(given.windows(DIR.len()).any(|w| w.iter().zip(DIR).all(|(&a, &b)| a == b as u16))
                || named(self.own)
                || self.addons.iter().filter_map(|b| section(b, b".cmdline")).any(named))
        });
        addons.filter(|t| !t.is_empty()).chain(one).chain(menu).chain(dir)
    }

    /// As the kernel's load options.
    unsafe fn set(&self, bs: &BootServices, kli: &mut LoadedImageProtocol) -> Result<(), Status> {
        let len = self.given.len() + self.own.len() + self.extra().map(|t| t.len() + 1).sum::<usize>();
        if len > 0 {
            let w = unsafe { core::slice::from_raw_parts_mut(pages(bs, (len + 1) * 2)? as *mut u16, len + 1) };
            let n = arguments(w, self.given, self.own, self.extra());
            kli.load_options = w.as_ptr() as *const c_void;
            kli.load_options_size = ((n + 1) * 2) as u32;
        }
        Ok(())
    }
}

/// Under Secure Boot a .cmdline is not overridden.
fn build_cmdline<'a>(
    this: Pe<'static>,
    given: &'static [u16],
    sb: bool,
    addons: &'a Addons,
    spin: bool,
    menu: bool,
    dir: Option<&'static [u8]>,
) -> Args<'a> {
    let cmdline = this.section(b".cmdline");
    let given = if sb && cmdline.is_some() { &[] } else { given };
    let own = if given.is_empty() { cmdline.map_or(&[][..], text) } else { &[] };
    Args { given, own, addons, spin, menu, dir }
}

/// A section's text: up to its NUL, without the spaces around it.
fn text(s: &[u8]) -> &[u8] {
    s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())].trim_ascii()
}

/// The kernel's arguments in `w`, a NUL after them: `given`, else `own`, then each of `extra` after a space.
/// Returns how many characters they are.
pub fn arguments<'a>(w: &mut [u16], given: &[u16], own: &[u8], extra: impl Iterator<Item = &'a [u8]>) -> usize {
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

const MAGIC: &str = concat!("#### LoaderInfo: psboot-stub ", env!("CARGO_PKG_VERSION"), " ####\0");

/// The version bootctl shows for the image, as systemd-stub's.
#[used]
#[unsafe(link_section = ".sdmagic")]
static SDMAGIC: [u8; MAGIC.len()] = *MAGIC.as_bytes().first_chunk().unwrap();

/// For the panic handler.
static mut SYSTEM: *const SystemTable = null();

/// Says so on the console, and restarts after a while.
#[cfg(not(test))]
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
                (rt.reset_system)(uefi_raw::table::runtime::ResetType::COLD, Status::ABORTED, 0, null());
            }
        }
    }
    loop {}
}
